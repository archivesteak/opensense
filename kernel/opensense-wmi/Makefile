# SPDX-License-Identifier: GPL-2.0-or-later
KVERSION ?= $(shell uname -r)
KDIR ?= /lib/modules/$(KVERSION)/build
PWD := $(CURDIR)

.PHONY: all clean install

all:
	$(MAKE) -C "$(KDIR)" M="$(PWD)" modules

clean:
	$(MAKE) -C "$(KDIR)" M="$(PWD)" clean

install:
	$(MAKE) -C "$(KDIR)" M="$(PWD)" modules_install
	depmod -a "$(KVERSION)"
