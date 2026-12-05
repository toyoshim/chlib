# Copyright 2026 Takashi Toyoshima <toyoshim@gmail.com>. All rights reserved.
# Use of this source code is governed by a BSD-style license that can be
# found in the LICENSE file.
#
# Build all 7 CH559 examples using the Aun compiler (`aun build`):
#   make all
#   make ble_example
#   make test

AUN      ?= ./third_party/aun/target/release/aun
AUNFLAGS ?= --release
OUT_DIR  ?= build/aun

CORE_SRCS = \
	src/ch559_target.aun \
	src/io.aun \
	src/ch559.aun \
	src/gpio.aun \
	src/serial.aun \
	src/timer3.aun

EXAMPLES = \
	timer3_example \
	aes_example \
	i2c_host_example \
	i2c_device_example \
	cdc_example \
	hid_example \
	ble_example

.PHONY: all clean test $(EXAMPLES)

all: $(EXAMPLES)

test:
	$(AUN) test aun.toml

clean:
	rm -rf $(OUT_DIR)

$(OUT_DIR):
	mkdir -p $(OUT_DIR)

timer3_example: $(OUT_DIR)
	$(AUN) build $(AUNFLAGS) -o $(OUT_DIR) example/timer3_example.aun $(CORE_SRCS)

aes_example: $(OUT_DIR)
	$(AUN) build $(AUNFLAGS) -o $(OUT_DIR) example/aes_example.aun $(CORE_SRCS) \
		src/crypto/aes.aun

i2c_host_example: $(OUT_DIR)
	$(AUN) build $(AUNFLAGS) -o $(OUT_DIR) example/i2c_host_example.aun $(CORE_SRCS) \
		src/i2c.aun

i2c_device_example: $(OUT_DIR)
	$(AUN) build $(AUNFLAGS) -o $(OUT_DIR) example/i2c_device_example.aun $(CORE_SRCS) \
		src/i2c.aun

cdc_example: $(OUT_DIR)
	$(AUN) build $(AUNFLAGS) -o $(OUT_DIR) example/cdc_example.aun $(CORE_SRCS) \
		src/usb/usb.aun src/usb/usb_device.aun src/usb/cdc_device.aun

hid_example: $(OUT_DIR)
	$(AUN) build $(AUNFLAGS) -o $(OUT_DIR) example/hid_example.aun $(CORE_SRCS) \
		src/usb/usb.aun src/usb/usb_device.aun src/usb/hid_device.aun

ble_example: $(OUT_DIR)
	$(AUN) build $(AUNFLAGS) -o $(OUT_DIR) example/ble_example.aun $(CORE_SRCS) \
		src/crypto/aes.aun \
		src/ble/hci.aun src/ble/l2cap.aun src/ble/att.aun src/ble/smp.aun \
		src/usb/usb.aun src/usb/usb_host.aun \
		src/usb/ble/ble_peripheral.aun src/usb/ble/ble_hid_peripheral.aun
