# chlib

CH559 Peripheral Library (Aun & C).

## Build/Test Status

![Aun CI](https://github.com/toyoshim/chlib/actions/workflows/aun.yml/badge.svg)
![C/C++ CI](https://github.com/toyoshim/chlib/actions/workflows/c-cpp.yml/badge.svg)

## Aun Build & Test

### Prerequisites

- Rust toolchain (`cargo`) for building `third_party/aun` and running `sim_tests`
- Submodules initialized:

```sh
git submodule update --init --recursive
```

### Build the Aun Compiler CLI

```sh
cargo build --manifest-path third_party/aun/Cargo.toml --bin aun --release
```

### Run Host Unit Tests (`aun test`)

Pure hardware-independent modules (`aes`, `hci`, `l2cap`, `att`, `hid_types`) include `#[test]` unit tests executed on the Aun host interpreter via [aun.toml](aun.toml):

```sh
make -f example/Makefile.aun test
# or directly:
./third_party/aun/target/release/aun test aun.toml
```

### Build All 7 CH559 Firmware Examples (`aun build`)

```sh
make -f example/Makefile.aun all
# Individual example:
make -f example/Makefile.aun ble_example
```

Outputs (`.ihx`, `.bin`, `.asm`, `.sym`) are written to `example/build/aun/`.

### Run `sim559` Hardware-Simulation Tests

The `sim_tests` crate compiles the Aun modules and examples for CH559 (MCS-51), executes them on `third_party/sim559`, and verifies behavior against SDCC baselines:

```sh
cd sim_tests
cargo test --release -- --nocapture
```

## Module Overview (`src/`)

- **Core & Peripherals**: `ch559_target.aun`, `io.aun`, `ch559.aun`, `gpio.aun`, `serial.aun`, `timer3.aun`, `uart1.aun`, `pwm1.aun`, `adc.aun`, `flash.aun`, `led.aun`, `i2c.aun`
- **Crypto**: `crypto/aes.aun` (AES-128)
- **USB Device**: `usb/usb.aun`, `usb/usb_device.aun`, `usb/cdc_device.aun`, `usb/hid_device.aun`
- **USB Host & HID**: `usb/usb_host.aun`, `usb/hid/hid_types.aun`, `usb/hid/hid.aun`, `usb/hid/hid_{dualshock3,guncon3,keyboard,mouse,switch,xbox}.aun`
- **BLE Peripheral & HID over GATT**: `ble/{hci,l2cap,att,smp}.aun`, `usb/ble/{ble_peripheral,ble_hid_peripheral}.aun`
- **Examples (`example/`)**: `timer3_example.aun`, `aes_example.aun`, `i2c_host_example.aun`, `i2c_device_example.aun`, `cdc_example.aun`, `hid_example.aun`, `ble_example.aun`
