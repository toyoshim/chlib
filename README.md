# chlib

CH559 Peripheral Library written in [Aun](https://github.com/toyoshim-i/aun).

![Aun CI](https://github.com/toyoshim/chlib/actions/workflows/aun.yml/badge.svg)

> **Note (Legacy C version)**: The previous C / SDCC implementation is preserved on the [`legacy`](https://github.com/toyoshim/chlib/tree/legacy) branch.

## About Aun

[Aun](https://github.com/toyoshim-i/aun) is a systems programming language and whole-program optimizing toolchain designed for 8-bit microcontrollers and retro CPUs (such as MCS-51 / CH559 and Z80). Key features used in `chlib` include:

- **8-bit-first type system**: explicit integer widths (`u8`, `u16`, `u32`, `bool`) with no implicit promotion, ranged types (`T in a..=b`), and bit-packed `#[bits]` structs.
- **First-class state machines**: built-in `machine` / `state` / `transitions` with compile-time transition checking and state-scoped payloads.
- **Static memory layout (*Uchiguri*)**: explicit Harvard memory spaces (`Data`, `XData`, `Sfr`, `Sbit`, `Code`), whole-program static RAM overlay allocation without stack frames, and compile-time stack-depth verification.
- **ISR safety & integrated testing**: `#[interrupt]` / `#[owned_by(...)]` / lock-free `Queue<T, N>` contracts, plus a built-in host IR interpreter (`aun test`).

### Why Aun? (ROM Size & Speed vs Legacy C / SDCC 4.5.0)

Across all 7 CH559 examples, Aun reduces total firmware ROM by **32.2% (-25.3 KB)** while also outperforming SDCC 4.5.0 in pure CPU compute speed (**1.90x faster** AES-128, faster I2C Timer0 ISR):

![CH559 Firmware ROM Size: Aun vs C (SDCC 4.5.0)](docs/rom_size_comparison.svg)

## Build & Test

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
make test
# or directly:
./third_party/aun/target/release/aun test aun.toml
```

### Build All 7 CH559 Firmware Examples (`aun build`)

```sh
make all
# Individual example:
make ble_example
```

Outputs (`.ihx`, `.bin`, `.asm`, `.sym`) are written to `build/aun/`.

### Run `sim559` Hardware-Simulation Tests

The `sim_tests` crate compiles the Aun modules and examples for CH559 (MCS-51) and executes them on [sim559](https://github.com/toyoshim-i/sim559) (`third_party/sim559`):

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
