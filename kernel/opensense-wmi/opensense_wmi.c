// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * Companion ACPI-WMI kernel module for OpenSense.
 *
 * Exposes Acer's gaming, action, battery, event, and BIOS settings WMI
 * classes through /dev/opensense-wmi (root-only misc char device).
 */

#define pr_fmt(fmt) KBUILD_MODNAME ": " fmt

#include <linux/acpi.h>
#include <linux/atomic.h>
#include <linux/bitops.h>
#include <linux/capability.h>
#include <linux/device.h>
#include <linux/errno.h>
#include <linux/fs.h>
#include <linux/init.h>
#include <linux/kernel.h>
#include <linux/kfifo.h>
#include <linux/ktime.h>
#include <linux/limits.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/spinlock.h>
#include <linux/string.h>
#include <linux/uaccess.h>
#include <linux/version.h>
#include <linux/wait.h>
#include <linux/wmi.h>

#include "opensense_wmi.h"

#define OPENSENSE_WMI_FIFO_DEPTH 64

static bool force_register;
module_param(force_register, bool, 0444);
MODULE_PARM_DESC(force_register,
		 "Register /dev/opensense-wmi even without Acer WMI GUIDs");

static const char *const opensense_wmi_class_names[OPENSENSE_WMI_CLASS_COUNT] = {
	[OPENSENSE_WMI_CLASS_GAMING]      = "AcerGamingFunction",
	[OPENSENSE_WMI_CLASS_ACTION]      = "APGeAction",
	[OPENSENSE_WMI_CLASS_BATTERY]     = "BatteryControl",
	[OPENSENSE_WMI_CLASS_EVENT]       = "APGeEvent",
	[OPENSENSE_WMI_CLASS_BIOS_METHOD] = "MethodForPowerShell",
	[OPENSENSE_WMI_CLASS_BIOS_LIST]   = "ListBIOSSettings",
};

struct opensense_wmi_state {
	/*
	 * Lock ordering: always acquire dev_lock before call_lock.
	 * event_lock is a leaf spinlock and may be taken from WMI notify context.
	 */
	struct mutex dev_lock;
	struct mutex call_lock;

	bool misc_registered;
	struct wmi_device *devs[OPENSENSE_WMI_CLASS_COUNT];
	u32 present_mask;
	u32 bios_list_count;
	atomic_t event_active;

	spinlock_t event_lock;
	u32 event_seq;
	DECLARE_KFIFO(event_fifo, struct opensense_wmi_event,
		      OPENSENSE_WMI_FIFO_DEPTH);
	wait_queue_head_t event_wq;
};

static struct opensense_wmi_state g_state;

static int opensense_wmi_acpi_to_errno(acpi_status status)
{
	switch (status) {
	case AE_OK:
		return 0;
	case AE_NOT_FOUND:
	case AE_NOT_EXIST:
		return -ENOENT;
	case AE_BAD_PARAMETER:
		return -EINVAL;
	case AE_SUPPORT:
	case AE_NOT_IMPLEMENTED:
		return -EOPNOTSUPP;
	case AE_NO_MEMORY:
		return -ENOMEM;
	case AE_TIME:
		return -ETIMEDOUT;
	case AE_ACCESS:
		return -EACCES;
	default:
		return -EIO;
	}
}

static int opensense_wmi_encode_acpi_obj(const union acpi_object *obj,
					 u32 *out_type, u32 *out_len,
					 u8 *out_buf, u32 buf_cap)
{
	__le64 val;

	if (!obj) {
		*out_type = OPENSENSE_WMI_TYPE_NONE;
		*out_len = 0;
		return 0;
	}

	switch (obj->type) {
	case ACPI_TYPE_INTEGER:
		if (buf_cap < sizeof(val))
			return -EMSGSIZE;
		val = cpu_to_le64(obj->integer.value);
		memcpy(out_buf, &val, sizeof(val));
		*out_type = OPENSENSE_WMI_TYPE_INTEGER;
		*out_len = sizeof(val);
		return 0;

	case ACPI_TYPE_BUFFER:
		if (obj->buffer.length > buf_cap)
			return -EMSGSIZE;
		if (obj->buffer.length > 0 && !obj->buffer.pointer)
			return -EIO;
		if (obj->buffer.length > 0)
			memcpy(out_buf, obj->buffer.pointer,
			       obj->buffer.length);
		*out_type = OPENSENSE_WMI_TYPE_BUFFER;
		*out_len = obj->buffer.length;
		return 0;

	case ACPI_TYPE_STRING:
		if (obj->string.length > buf_cap)
			return -EMSGSIZE;
		if (obj->string.length > 0 && !obj->string.pointer)
			return -EIO;
		if (obj->string.length > 0)
			memcpy(out_buf, obj->string.pointer,
			       obj->string.length);
		*out_type = OPENSENSE_WMI_TYPE_STRING;
		*out_len = obj->string.length;
		return 0;

	default:
		pr_debug("unsupported ACPI return object type %u\n", obj->type);
		*out_type = OPENSENSE_WMI_TYPE_NONE;
		*out_len = 0;
		return -EPROTO;
	}
}

static bool opensense_wmi_event_fifo_empty(void)
{
	unsigned long flags;
	bool empty;

	spin_lock_irqsave(&g_state.event_lock, flags);
	empty = kfifo_is_empty(&g_state.event_fifo);
	spin_unlock_irqrestore(&g_state.event_lock, flags);

	return empty;
}

static int opensense_wmi_open(struct inode *inode, struct file *file)
{
	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;

	return nonseekable_open(inode, file);
}

static ssize_t opensense_wmi_read(struct file *file, char __user *buf,
				  size_t count, loff_t *ppos)
{
	struct opensense_wmi_event ev;
	unsigned long flags;
	bool got;
	int ret;

	if (count < sizeof(ev))
		return -EINVAL;

	for (;;) {
		spin_lock_irqsave(&g_state.event_lock, flags);
		got = kfifo_get(&g_state.event_fifo, &ev) != 0;
		spin_unlock_irqrestore(&g_state.event_lock, flags);

		if (got)
			break;

		if (!atomic_read(&g_state.event_active))
			return -ENODEV;

		if (file->f_flags & O_NONBLOCK)
			return -EAGAIN;

		ret = wait_event_interruptible(
			g_state.event_wq,
			!opensense_wmi_event_fifo_empty() ||
				!atomic_read(&g_state.event_active));
		if (ret)
			return ret;
	}

	if (copy_to_user(buf, &ev, sizeof(ev)))
		return -EFAULT;

	return sizeof(ev);
}

static __poll_t opensense_wmi_poll(struct file *file, poll_table *wait)
{
	unsigned long flags;
	__poll_t mask = 0;

	poll_wait(file, &g_state.event_wq, wait);

	spin_lock_irqsave(&g_state.event_lock, flags);
	if (!kfifo_is_empty(&g_state.event_fifo))
		mask |= EPOLLIN | EPOLLRDNORM;
	else if (!atomic_read(&g_state.event_active))
		mask |= EPOLLHUP;
	spin_unlock_irqrestore(&g_state.event_lock, flags);

	return mask;
}

static long opensense_wmi_ioctl_get_info(void __user *argp)
{
	struct opensense_wmi_info info;
	int ret;

	memset(&info, 0, sizeof(info));

	ret = mutex_lock_interruptible(&g_state.call_lock);
	if (ret)
		return ret;

	info.abi_version = OPENSENSE_WMI_ABI_VERSION;
	info.present_mask = g_state.present_mask;
	info.bios_list_count = g_state.bios_list_count;
	info.flags = atomic_read(&g_state.event_active) ?
		     OPENSENSE_WMI_FLAG_EVENT_ACTIVE : 0;

	mutex_unlock(&g_state.call_lock);

	if (copy_to_user(argp, &info, sizeof(info)))
		return -EFAULT;

	return 0;
}

static long opensense_wmi_ioctl_eval_method(void __user *argp)
{
	struct opensense_wmi_method_call *call;
	struct acpi_buffer in;
	struct acpi_buffer out;
	struct wmi_device *wdev;
	acpi_status status;
	int ret;

	call = kzalloc(sizeof(*call), GFP_KERNEL);
	if (!call)
		return -ENOMEM;

	if (copy_from_user(call, argp, sizeof(*call))) {
		ret = -EFAULT;
		goto out_free;
	}

	if (call->class_id >= OPENSENSE_WMI_CLASS_COUNT ||
	    call->instance > U8_MAX ||
	    call->in_len > OPENSENSE_WMI_MAX_BUF) {
		ret = -EINVAL;
		goto out_free;
	}

	if (call->class_id == OPENSENSE_WMI_CLASS_EVENT) {
		ret = -EOPNOTSUPP;
		goto out_free;
	}

	call->out_type = OPENSENSE_WMI_TYPE_NONE;
	call->out_len = 0;
	memset(call->out_buf, 0, sizeof(call->out_buf));

	in.length = call->in_len;
	in.pointer = call->in_len ? call->in_buf : NULL;
	out.length = ACPI_ALLOCATE_BUFFER;
	out.pointer = NULL;

	ret = mutex_lock_interruptible(&g_state.call_lock);
	if (ret)
		goto out_free;

	wdev = g_state.devs[call->class_id];
	if (!wdev) {
		mutex_unlock(&g_state.call_lock);
		ret = -ENODEV;
		goto out_free;
	}

	if (call->instance >= wmidev_instance_count(wdev)) {
		mutex_unlock(&g_state.call_lock);
		ret = -EINVAL;
		goto out_free;
	}

	status = wmidev_evaluate_method(wdev, (u8)call->instance,
					call->method_id, &in, &out);
	mutex_unlock(&g_state.call_lock);

	if (ACPI_FAILURE(status)) {
		pr_debug("eval class=%u inst=%u method=%u failed: 0x%x\n",
			 call->class_id, call->instance, call->method_id,
			 status);
		kfree(out.pointer);
		ret = opensense_wmi_acpi_to_errno(status);
		goto out_free;
	}

	ret = opensense_wmi_encode_acpi_obj(out.pointer, &call->out_type,
					    &call->out_len, call->out_buf,
					    sizeof(call->out_buf));
	kfree(out.pointer);
	if (ret)
		goto out_free;

	if (copy_to_user(argp, call, sizeof(*call)))
		ret = -EFAULT;

out_free:
	kfree(call);
	return ret;
}

static long opensense_wmi_ioctl_query_block(void __user *argp)
{
	struct opensense_wmi_block_query *query;
	struct wmi_device *wdev;
	union acpi_object *obj;
	int ret;

	query = kzalloc(sizeof(*query), GFP_KERNEL);
	if (!query)
		return -ENOMEM;

	if (copy_from_user(query, argp, sizeof(*query))) {
		ret = -EFAULT;
		goto out_free;
	}

	if (query->class_id >= OPENSENSE_WMI_CLASS_COUNT ||
	    query->instance > U8_MAX) {
		ret = -EINVAL;
		goto out_free;
	}

	if (query->class_id == OPENSENSE_WMI_CLASS_EVENT) {
		ret = -EOPNOTSUPP;
		goto out_free;
	}

	query->out_type = OPENSENSE_WMI_TYPE_NONE;
	query->out_len = 0;
	memset(query->out_buf, 0, sizeof(query->out_buf));

	ret = mutex_lock_interruptible(&g_state.call_lock);
	if (ret)
		goto out_free;

	wdev = g_state.devs[query->class_id];
	if (!wdev) {
		mutex_unlock(&g_state.call_lock);
		ret = -ENODEV;
		goto out_free;
	}

	if (query->instance >= wmidev_instance_count(wdev)) {
		mutex_unlock(&g_state.call_lock);
		ret = -EINVAL;
		goto out_free;
	}

	obj = wmidev_block_query(wdev, (u8)query->instance);
	mutex_unlock(&g_state.call_lock);

	if (IS_ERR_OR_NULL(obj)) {
		ret = obj ? PTR_ERR(obj) : -EIO;
		goto out_free;
	}

	ret = opensense_wmi_encode_acpi_obj(obj, &query->out_type,
					    &query->out_len, query->out_buf,
					    sizeof(query->out_buf));
	kfree(obj);
	if (ret)
		goto out_free;

	if (copy_to_user(argp, query, sizeof(*query)))
		ret = -EFAULT;

out_free:
	kfree(query);
	return ret;
}

static long opensense_wmi_ioctl(struct file *file, unsigned int cmd,
				unsigned long arg)
{
	void __user *argp = (void __user *)arg;

	switch (cmd) {
	case OPENSENSE_WMI_IOCTL_GET_INFO:
		return opensense_wmi_ioctl_get_info(argp);
	case OPENSENSE_WMI_IOCTL_EVAL_METHOD:
		return opensense_wmi_ioctl_eval_method(argp);
	case OPENSENSE_WMI_IOCTL_QUERY_BLOCK:
		return opensense_wmi_ioctl_query_block(argp);
	default:
		return -ENOTTY;
	}
}

static const struct file_operations opensense_wmi_fops = {
	.owner          = THIS_MODULE,
	.open           = opensense_wmi_open,
	.read           = opensense_wmi_read,
	.poll           = opensense_wmi_poll,
	.unlocked_ioctl = opensense_wmi_ioctl,
	.compat_ioctl   = compat_ptr_ioctl,
	/*
	 * Leave .llseek NULL: nonseekable_open() clears FMODE_LSEEK so
	 * vfs_llseek() returns -ESPIPE, and no_llseek was removed in 6.12.
	 */
};

static struct miscdevice opensense_wmi_miscdev = {
	.minor = MISC_DYNAMIC_MINOR,
	.name  = OPENSENSE_WMI_DEV_NAME,
	.fops  = &opensense_wmi_fops,
	.mode  = 0600,
};

static int opensense_wmi_register_miscdev_locked(void)
{
	int ret;

	if (g_state.misc_registered)
		return 0;

	ret = misc_register(&opensense_wmi_miscdev);
	if (ret) {
		pr_err("failed to register /dev/%s: %d\n",
		       OPENSENSE_WMI_DEV_NAME, ret);
		return ret;
	}

	g_state.misc_registered = true;
	return 0;
}

static void opensense_wmi_deregister_miscdev(void)
{
	mutex_lock(&g_state.dev_lock);
	if (g_state.misc_registered) {
		misc_deregister(&opensense_wmi_miscdev);
		g_state.misc_registered = false;
	}
	mutex_unlock(&g_state.dev_lock);
}

static void opensense_wmi_notify(struct wmi_device *wdev,
				 union acpi_object *obj)
{
	struct opensense_wmi_event ev;
	unsigned long flags;
	u32 copy_len;
	u32 i;
	__le64 val;

	if ((unsigned int)(uintptr_t)dev_get_drvdata(&wdev->dev) !=
	    OPENSENSE_WMI_CLASS_EVENT)
		return;

	memset(&ev, 0, sizeof(ev));
	ev.timestamp_ns = ktime_get_boottime_ns();

	if (obj) {
		switch (obj->type) {
		case ACPI_TYPE_BUFFER:
			copy_len = min_t(u32, obj->buffer.length,
					 OPENSENSE_WMI_EVENT_MAX);
			if (copy_len > 0 && obj->buffer.pointer) {
				memcpy(ev.data, obj->buffer.pointer, copy_len);
				ev.data_len = copy_len;
			}
			break;

		case ACPI_TYPE_INTEGER:
			val = cpu_to_le64(obj->integer.value);
			memcpy(ev.data, &val, sizeof(val));
			ev.data_len = sizeof(val);
			break;

		case ACPI_TYPE_STRING:
			copy_len = min_t(u32, obj->string.length,
					 OPENSENSE_WMI_EVENT_MAX);
			if (copy_len > 0 && obj->string.pointer) {
				memcpy(ev.data, obj->string.pointer, copy_len);
				ev.data_len = copy_len;
			}
			break;

		case ACPI_TYPE_PACKAGE:
			if (obj->package.count > 0 && obj->package.elements) {
				const union acpi_object *first =
					&obj->package.elements[0];

				if (first->type == ACPI_TYPE_BUFFER) {
					copy_len = min_t(
						u32, first->buffer.length,
						OPENSENSE_WMI_EVENT_MAX);
					if (copy_len > 0 &&
					    first->buffer.pointer) {
						memcpy(ev.data,
						       first->buffer.pointer,
						       copy_len);
						ev.data_len = copy_len;
					}
				} else if (obj->package.count == 1 &&
					   first->type == ACPI_TYPE_INTEGER &&
					   first->integer.value > 0xFF) {
					val = cpu_to_le64(first->integer.value);
					memcpy(ev.data, &val, sizeof(val));
					ev.data_len = sizeof(val);
				} else {
					copy_len = min_t(
						u32, obj->package.count,
						OPENSENSE_WMI_EVENT_MAX);
					for (i = 0; i < copy_len; i++) {
						if (obj->package.elements[i].type !=
						    ACPI_TYPE_INTEGER)
							break;
						ev.data[i] =
							(u8)(obj->package.elements[i]
								     .integer.value &
							     0xFF);
					}
					ev.data_len = i;
				}
			}
			break;

		default:
			pr_debug("ignored APGeEvent ACPI type %u\n", obj->type);
			break;
		}
	}

	if (ev.data_len == 0)
		return;

	spin_lock_irqsave(&g_state.event_lock, flags);
	if (kfifo_is_full(&g_state.event_fifo))
		kfifo_skip(&g_state.event_fifo);
	ev.sequence = ++g_state.event_seq;
	kfifo_put(&g_state.event_fifo, ev);
	spin_unlock_irqrestore(&g_state.event_lock, flags);

	wake_up_interruptible(&g_state.event_wq);
}

static int opensense_wmi_probe(struct wmi_device *wdev, const void *context)
{
	unsigned int class_id = (unsigned int)(uintptr_t)context;
	int ret;

	if (class_id >= OPENSENSE_WMI_CLASS_COUNT)
		return -EINVAL;

	mutex_lock(&g_state.dev_lock);
	mutex_lock(&g_state.call_lock);

	if (g_state.devs[class_id]) {
		dev_warn(&wdev->dev,
			 "duplicate WMI instance for %s (class %u), ignoring\n",
			 opensense_wmi_class_names[class_id], class_id);
		ret = -EBUSY;
		goto out_unlock;
	}

	ret = opensense_wmi_register_miscdev_locked();
	if (ret)
		goto out_unlock;

	dev_set_drvdata(&wdev->dev, (void *)(uintptr_t)class_id);

	g_state.devs[class_id] = wdev;
	g_state.present_mask |= BIT(class_id);

	if (class_id == OPENSENSE_WMI_CLASS_BIOS_LIST)
		g_state.bios_list_count = wmidev_instance_count(wdev);
	if (class_id == OPENSENSE_WMI_CLASS_EVENT)
		atomic_set(&g_state.event_active, 1);

	dev_info(&wdev->dev, "bound %s (class %u, instances %u)\n",
		 opensense_wmi_class_names[class_id], class_id,
		 wmidev_instance_count(wdev));

out_unlock:
	mutex_unlock(&g_state.call_lock);
	mutex_unlock(&g_state.dev_lock);
	return ret;
}

static void opensense_wmi_remove(struct wmi_device *wdev)
{
	unsigned int class_id =
		(unsigned int)(uintptr_t)dev_get_drvdata(&wdev->dev);
	bool wake_events = false;

	if (class_id >= OPENSENSE_WMI_CLASS_COUNT)
		return;

	mutex_lock(&g_state.call_lock);
	if (g_state.devs[class_id] == wdev) {
		g_state.devs[class_id] = NULL;
		g_state.present_mask &= ~BIT(class_id);
		if (class_id == OPENSENSE_WMI_CLASS_BIOS_LIST)
			g_state.bios_list_count = 0;
		if (class_id == OPENSENSE_WMI_CLASS_EVENT) {
			atomic_set(&g_state.event_active, 0);
			wake_events = true;
		}
		dev_info(&wdev->dev, "unbound %s (class %u)\n",
			 opensense_wmi_class_names[class_id], class_id);
	}
	mutex_unlock(&g_state.call_lock);

	if (wake_events)
		wake_up_interruptible(&g_state.event_wq);
}

static const struct wmi_device_id opensense_wmi_id_table[] = {
	{ OPENSENSE_WMI_GUID_GAMING,      (const void *)(uintptr_t)OPENSENSE_WMI_CLASS_GAMING },
	{ OPENSENSE_WMI_GUID_ACTION,      (const void *)(uintptr_t)OPENSENSE_WMI_CLASS_ACTION },
	{ OPENSENSE_WMI_GUID_BATTERY,     (const void *)(uintptr_t)OPENSENSE_WMI_CLASS_BATTERY },
	{ OPENSENSE_WMI_GUID_EVENT,       (const void *)(uintptr_t)OPENSENSE_WMI_CLASS_EVENT },
	{ OPENSENSE_WMI_GUID_BIOS_METHOD, (const void *)(uintptr_t)OPENSENSE_WMI_CLASS_BIOS_METHOD },
	{ OPENSENSE_WMI_GUID_BIOS_LIST,   (const void *)(uintptr_t)OPENSENSE_WMI_CLASS_BIOS_LIST },
	{ }
};
MODULE_DEVICE_TABLE(wmi, opensense_wmi_id_table);

static struct wmi_driver opensense_wmi_driver = {
	.driver = {
		.name = OPENSENSE_WMI_DEV_NAME,
	},
	.id_table = opensense_wmi_id_table,
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 9, 0)
	.no_singleton = true,
#endif
	.probe = opensense_wmi_probe,
	.remove = opensense_wmi_remove,
	.notify = opensense_wmi_notify,
};

static int __init opensense_wmi_init(void)
{
	int ret;

	mutex_init(&g_state.dev_lock);
	mutex_init(&g_state.call_lock);
	spin_lock_init(&g_state.event_lock);
	init_waitqueue_head(&g_state.event_wq);
	INIT_KFIFO(g_state.event_fifo);
	atomic_set(&g_state.event_active, 0);

	if (force_register) {
		mutex_lock(&g_state.dev_lock);
		ret = opensense_wmi_register_miscdev_locked();
		mutex_unlock(&g_state.dev_lock);
		if (ret)
			goto err_destroy;
		pr_info("force_register enabled; registered /dev/%s\n",
			OPENSENSE_WMI_DEV_NAME);
	}

	ret = wmi_driver_register(&opensense_wmi_driver);
	if (ret) {
		pr_err("failed to register WMI driver: %d\n", ret);
		opensense_wmi_deregister_miscdev();
		goto err_destroy;
	}

	return 0;

err_destroy:
	mutex_destroy(&g_state.call_lock);
	mutex_destroy(&g_state.dev_lock);
	return ret;
}

static void __exit opensense_wmi_exit(void)
{
	wmi_driver_unregister(&opensense_wmi_driver);
	opensense_wmi_deregister_miscdev();
	mutex_destroy(&g_state.call_lock);
	mutex_destroy(&g_state.dev_lock);
}

module_init(opensense_wmi_init);
module_exit(opensense_wmi_exit);

MODULE_LICENSE("GPL");
MODULE_AUTHOR("OpenSense contributors");
MODULE_DESCRIPTION("OpenSense companion Acer ACPI-WMI driver");
MODULE_VERSION("0.9.0");
