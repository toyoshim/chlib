#[cfg(test)]
mod tests {
    use aun_mcs51::{CompileOptions, Mcs51Output, compile_mcs51};
    use sim559::loader::parse_intel_hex;
    use sim559::peripherals::gpio::LogicLevel;
    use sim559::peripherals::usb::UsbToken;
    use sim559::sim::{RunConfig, Simulator, StopReason, WatchpointTarget};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static INLINE_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn compile_aun_files(rel_files: &[&str], release: bool) -> Mcs51Output {
        let root = repo_root();
        let paths: Vec<PathBuf> = rel_files.iter().map(|p| root.join(p)).collect();
        let refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let (_name, prog) = aun_front::compile_files(&refs).unwrap_or_else(|errs| {
            panic!("aun-front failed for {rel_files:?}:\n{errs:#?}");
        });
        let opts = if release {
            CompileOptions::release()
        } else {
            CompileOptions::debug()
        };
        compile_mcs51(&prog, opts).unwrap_or_else(|e| {
            panic!("aun-mcs51 failed for {rel_files:?}: {e}");
        })
    }

    fn compile_aun_with_inline(
        rel_files: &[&str],
        inline_module_name: &str,
        inline_src: &str,
        release: bool,
    ) -> Mcs51Output {
        let root = repo_root();
        let seq = INLINE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_dir = std::env::temp_dir().join(format!(
            "chlib_sim_tests_{}_{}",
            std::process::id(),
            seq
        ));
        std::fs::create_dir_all(&tmp_dir).expect("create temp dir");
        let inline_path = tmp_dir.join(format!("{inline_module_name}.aun"));
        std::fs::write(&inline_path, inline_src).expect("write inline aun source");

        let mut paths: Vec<PathBuf> = rel_files.iter().map(|p| root.join(p)).collect();
        paths.push(inline_path);
        let refs: Vec<&Path> = paths.iter().map(|p| p.as_path()).collect();
        let result = aun_front::compile_files(&refs);
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let (_name, prog) = result.unwrap_or_else(|errs| {
            panic!("aun-front failed for inline `{inline_module_name}`:\n{errs:#?}");
        });
        let opts = if release {
            CompileOptions::release()
        } else {
            CompileOptions::debug()
        };
        compile_mcs51(&prog, opts).unwrap_or_else(|e| {
            panic!("aun-mcs51 failed for inline `{inline_module_name}`: {e}");
        })
    }

    fn intel_hex_code_bytes(hex: &str) -> usize {
        let img = parse_intel_hex(hex).expect("parse intel hex");
        img.segments.iter().map(|(_, data)| data.len()).sum()
    }

    fn run_hex_uart0(hex: &str, max_cycles: u64) -> (Simulator, String, u64) {
        let mut sim = Simulator::new();
        sim.load_intel_hex(hex, true).expect("load intel hex");
        let outcome = sim.run(RunConfig {
            max_cycles: Some(max_cycles),
            stop_on_halt: true,
            ..Default::default()
        });
        let tx = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
        (sim, tx, outcome.cycles_executed)
    }

    fn print_aun_metrics(name: &str, out: &Mcs51Output, cycles: Option<u64>) {
        match cycles {
            Some(c) => eprintln!(
                "[Aun --release] {name}: ROM={} B, Data={} B, XData={} B, Stack={} B, sim559 cycles={c}",
                out.resident_bin.len(),
                out.data_bytes,
                out.xdata_bytes,
                out.idata_stack_bytes
            ),
            None => eprintln!(
                "[Aun --release] {name}: ROM={} B, Data={} B, XData={} B, Stack={} B",
                out.resident_bin.len(),
                out.data_bytes,
                out.xdata_bytes,
                out.idata_stack_bytes
            ),
        }
    }

    #[test]
    fn phase1_aes_example_matches_sdcc_on_sim559() {
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/crypto/aes.aun",
            "example/aes_example.aun",
        ];
        let expected_lines = [
            "AES-128 Example (FIPS 197 C.1)",
            "key:    000102030405060708090a0b0c0d0e0f",
            "pt:     00112233445566778899aabbccddeeff",
            "ct:     69c4e0d86a7b0430d8cdb78070b4c55a",
            "expect: 69c4e0d86a7b0430d8cdb78070b4c55a",
            "PASS",
        ];

        for release in [false, true] {
            let out = compile_aun_files(&files, release);
            let (_sim, tx, cycles) = run_hex_uart0(&out.intel_hex, 2_000_000);
            for line in expected_lines {
                assert!(
                    tx.contains(line),
                    "aes_example (release={release}) missing `{line}` in UART0 output:\n{tx}"
                );
            }
            if release {
                print_aun_metrics("aes_example", &out, Some(cycles));
            }
        }

        // Compare against SDCC baseline if built
        let sdcc_ihx = repo_root().join("example/build/aes_example.ihx");
        if let Ok(hex) = std::fs::read_to_string(&sdcc_ihx) {
            let rom_bytes = intel_hex_code_bytes(&hex);
            let (_sim, tx, cycles) = run_hex_uart0(&hex, 2_000_000);
            for line in expected_lines {
                assert!(
                    tx.contains(line),
                    "SDCC aes_example missing `{line}` in UART0 output:\n{tx}"
                );
            }
            eprintln!("[SDCC baseline] aes_example: ROM={rom_bytes} B, sim559 cycles={cycles}");
        }
    }

    struct Timer3RunSummary {
        uart0_tx: String,
        p1_dir: u8,
        p1_5_events_us: Vec<(u64, LogicLevel)>,
        tmr3_irq_times_us: Vec<u64>,
    }

    fn resolve_irq_entry(sim: &Simulator, vector_addr: u16) -> u16 {
        // sim559 dispatches an IRQ and executes the instruction at the vector
        // address in the same CPU step, so setting a breakpoint at the jump
        // target (LJMP or AJMP) catches ISR entry reliably for both Aun and SDCC.
        let op = sim.memory.read_code(vector_addr);
        if op == 0x02 {
            // LJMP addr16
            let hi = sim.memory.read_code(vector_addr + 1) as u16;
            let lo = sim.memory.read_code(vector_addr + 2) as u16;
            (hi << 8) | lo
        } else if (op & 0x1F) == 0x01 {
            // AJMP addr11 (within the 2KB page of vector_addr + 2)
            let lo = sim.memory.read_code(vector_addr + 1) as u16;
            ((vector_addr + 2) & 0xF800) | (((op & 0xE0) as u16) << 3) | lo
        } else {
            vector_addr
        }
    }

    fn run_timer3_example_sim(hex: &str, duration_us: u64) -> Timer3RunSummary {
        const TMR3_IRQ_VECTOR: u16 = 0x003B; // INT_NO_TMR3 = 7 => 0x0003 + 7 * 8

        let mut sim = Simulator::new();
        sim.load_intel_hex(hex, true).expect("load intel hex");
        sim.add_watchpoint(WatchpointTarget::Gpio { port: 1, pin: 5 });
        let tmr3_isr_entry = resolve_irq_entry(&sim, TMR3_IRQ_VECTOR);
        sim.breakpoints.insert(tmr3_isr_entry);

        let target_ns = duration_us * 1_000;
        let mut p1_5_events_us = Vec::new();
        let mut tmr3_irq_times_us = Vec::new();

        while sim.time_ns() < target_ns {
            let rem_us = ((target_ns - sim.time_ns()) as f64) / 1_000.0;
            let outcome = sim.run(RunConfig {
                duration_us: Some(rem_us.max(1.0)),
                stop_on_halt: true,
                ..Default::default()
            });
            let t_us = outcome.time_ns / 1_000;
            match outcome.stop_reason {
                StopReason::Watchpoint { .. } => {
                    let level = sim.peripherals.gpio.snapshot_pins()[1][5];
                    p1_5_events_us.push((t_us, level));
                }
                StopReason::Breakpoint { pc } if pc == tmr3_isr_entry => {
                    tmr3_irq_times_us.push(t_us);
                }
                StopReason::Completed => break,
                other => panic!("unexpected stop reason in timer3_example at {t_us}us: {other:?}"),
            }
        }

        let uart0_tx = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
        let p1_dir = sim.peripherals.read_sfr(0xBA, false, &sim.memory);
        Timer3RunSummary {
            uart0_tx,
            p1_dir,
            p1_5_events_us,
            tmr3_irq_times_us,
        }
    }

    #[test]
    fn phase1_timer3_example_toggles_p1_5_and_fires_1s_irq() {
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/gpio.aun",
            "src/timer3.aun",
            "example/timer3_example.aun",
        ];

        for release in [false, true] {
            let out = compile_aun_files(&files, release);
            let summary = run_timer3_example_sim(&out.intel_hex, 1_100_000);
            assert!(
                summary.uart0_tx.contains("Timer3 Example"),
                "timer3_example (release={release}) missing banner in UART0:\n{}",
                summary.uart0_tx
            );
            assert_ne!(
                summary.p1_dir & 0x20,
                0,
                "expected P1_DIR.5 set for LED output (P1_DIR=0x{:02X})",
                summary.p1_dir
            );
            // Filter out initial pin_mode() setup transients (High -> HighZ -> High near t=0).
            let toggles: Vec<(u64, LogicLevel)> = summary
                .p1_5_events_us
                .iter()
                .copied()
                .filter(|(t_us, lvl)| *t_us >= 10_000 && *lvl != LogicLevel::HighZ)
                .collect();
            assert!(
                toggles.len() >= 2,
                "expected at least 2 P1.5 toggle events within 1.1s (release={release}), got: {:?}",
                toggles
            );
            let (first_t, first_lvl) = toggles[0];
            assert_eq!(first_lvl, LogicLevel::Low, "first P1.5 toggle should drive Low");
            assert!(
                (480_000..=520_000).contains(&first_t),
                "first P1.5 toggle expected around 500ms, got {first_t}us"
            );
            let (second_t, second_lvl) = toggles[1];
            assert_eq!(second_lvl, LogicLevel::High, "second P1.5 toggle should drive High");
            assert!(
                (980_000..=1_020_000).contains(&second_t),
                "second P1.5 toggle expected around 1000ms, got {second_t}us"
            );
            assert_eq!(
                summary.tmr3_irq_times_us.len(),
                1,
                "expected exactly 1 Timer3 1s IRQ within 1.1s (release={release}), got: {:?}",
                summary.tmr3_irq_times_us
            );
            let irq_t = summary.tmr3_irq_times_us[0];
            assert!(
                (980_000..=1_020_000).contains(&irq_t),
                "Timer3 1s IRQ expected around 1000ms, got {irq_t}us"
            );

            if release {
                print_aun_metrics("timer3_example", &out, None);
                eprintln!(
                    "  P1.5 toggles: {:?}, Timer3 IRQs: {:?}",
                    &toggles[..toggles.len().min(4)],
                    summary.tmr3_irq_times_us
                );
            }
        }

        // Compare against SDCC baseline if built
        let sdcc_ihx = repo_root().join("example/build/timer3_example.ihx");
        if let Ok(hex) = std::fs::read_to_string(&sdcc_ihx) {
            let rom_bytes = intel_hex_code_bytes(&hex);
            let summary = run_timer3_example_sim(&hex, 1_100_000);
            let toggles: Vec<(u64, LogicLevel)> = summary
                .p1_5_events_us
                .iter()
                .copied()
                .filter(|(t_us, lvl)| *t_us >= 10_000 && *lvl != LogicLevel::HighZ)
                .collect();
            assert!(summary.uart0_tx.contains("Timer3 Example"));
            assert_ne!(summary.p1_dir & 0x20, 0);
            assert!(toggles.len() >= 2);
            assert_eq!(toggles[0].1, LogicLevel::Low);
            assert_eq!(toggles[1].1, LogicLevel::High);
            assert_eq!(summary.tmr3_irq_times_us.len(), 1);
            eprintln!(
                "[SDCC baseline] timer3_example: ROM={rom_bytes} B, P1.5 toggles={:?}, Timer3 IRQs={:?}",
                &toggles[..toggles.len().min(4)],
                summary.tmr3_irq_times_us
            );
        }
    }

    #[test]
    fn phase1_gpio_and_serial_unit_on_sim559() {
        let harness = r#"
use ch559::*;
use gpio::*;
use serial::*;

pub fn main() {
    ch559_initialize();

    // Test serial formatting helpers
    serial_print("HEX:");
    serial_print_hex_u8(0xA5u8);
    serial_println("");

    serial_print("BIN:");
    serial_print_bin_u8(0x5Au8);
    serial_println("");

    serial_print("DEC:");
    serial_print_dec_i16(0i16);
    serial_putc(b',');
    serial_print_dec_i16(7i16);
    serial_putc(b',');
    serial_print_dec_i16(42i16);
    serial_putc(b',');
    serial_print_dec_i16(123i16);
    serial_putc(b',');
    serial_print_dec_i16(-89i16);
    serial_println("");

    // Test GPIO pin_mode / digital_write / digital_read across ports 1, 2, 4
    pin_mode(1u8, 4u8, PinMode::Output);
    digital_write(1u8, 4u8, Level::Low);
    let r1_lo: Level = digital_read(1u8, 4u8);
    digital_write(1u8, 4u8, Level::High);
    let r1_hi: Level = digital_read(1u8, 4u8);

    pin_mode(2u8, 3u8, PinMode::Output);
    digital_write(2u8, 3u8, Level::Low);
    let r2_lo: Level = digital_read(2u8, 3u8);

    pin_mode(4u8, 2u8, PinMode::Output);
    digital_write(4u8, 2u8, Level::Low);
    let r4_lo: Level = digital_read(4u8, 2u8);
    digital_write(4u8, 2u8, Level::High);
    let r4_hi: Level = digital_read(4u8, 2u8);

    if r1_lo == Level::Low && r1_hi == Level::High
        && r2_lo == Level::Low
        && r4_lo == Level::Low && r4_hi == Level::High
    {
        serial_println("GPIO:PASS");
    } else {
        serial_println("GPIO:FAIL");
    }

    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/gpio.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "gpio_serial_test", harness, release);
            let (_sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 2_000_000);
            for expected in [
                "HEX:a5",
                "BIN:01011010",
                "DEC:0,7,42,123,-89",
                "GPIO:PASS",
            ] {
                assert!(
                    tx.contains(expected),
                    "gpio/serial test (release={release}) missing `{expected}` in UART0:\n{tx}"
                );
            }
        }
    }

    #[test]
    fn phase1_timer3_sec_and_usec_on_sim559() {
        let harness = r#"
use ch559::*;
use serial::*;
use timer3::*;

pub fn main() {
    ch559_initialize();
    timer3_tick_init();

    // 640us >> 6 + 1 = 11 ticks
    let ticks: u16 = timer3_tick_from_usec(640u16);
    serial_print("USEC:");
    serial_print_dec_i16(ticks as i16);
    serial_println("");

    let s0: u16 = timer3_tick_sec();
    serial_print("SEC0:");
    serial_print_dec_i16(s0 as i16);
    serial_println("");

    // Wait for the 1-second Timer3 ISR to increment SEC_FROM_INIT
    while timer3_tick_sec() == 0u16 {}

    let s1: u16 = timer3_tick_sec();
    serial_print("SEC1:");
    serial_print_dec_i16(s1 as i16);
    serial_println("");

    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/timer3.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "timer3_sec_test", harness, release);
            let mut sim = Simulator::new();
            sim.load_intel_hex(&out.intel_hex, true).expect("load intel hex");
            let outcome = sim.run(RunConfig {
                duration_us: Some(1_100_000.0),
                stop_on_halt: true,
                ..Default::default()
            });
            let tx = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
            for expected in ["USEC:11", "SEC0:0", "SEC1:1"] {
                assert!(
                    tx.contains(expected),
                    "timer3_sec test (release={release}) missing `{expected}` after {}us:\n{tx}",
                    outcome.time_ns / 1_000
                );
            }
        }
    }

    #[test]
    fn phase2_uart1_tx_rx_on_sim559() {
        let harness = r#"
use ch559::*;
use uart1::*;

pub fn main() {
    ch559_initialize();
    uart1_init(UART1_P2, Uart1Speed::Baud115200);
    uart1_send(b'H');
    uart1_send(b'i');

    // Echo 2 bytes injected into UART1 RX
    let c0: u8 = uart1_recv();
    let c1: u8 = uart1_recv();
    uart1_send(c0);
    uart1_send(c1);
    while !uart1_sent() {}
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/uart1.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "uart1_test", harness, release);
            let mut sim = Simulator::new();
            sim.load_intel_hex(&out.intel_hex, true).expect("load hex");
            // Let uart1_init() finish configuring FIFO and 115200 baud before injecting RX bytes.
            sim.run(RunConfig {
                duration_us: Some(500.0),
                stop_on_halt: true,
                ..Default::default()
            });
            sim.peripherals.uart1.inject_rx(b"OK");
            let outcome = sim.run(RunConfig {
                max_cycles: Some(2_000_000),
                stop_on_halt: true,
                ..Default::default()
            });
            let tx = String::from_utf8_lossy(&sim.peripherals.uart1.tx_log).to_string();
            assert_eq!(
                tx, "HiOK",
                "uart1 test (release={release}) mismatch after {} cycles: {tx:?}",
                outcome.cycles_executed
            );
        }
    }

    #[test]
    fn phase2_pwm1_and_adc_on_sim559() {
        let harness = r#"
use adc::*;
use ch559::*;
use pwm1::*;
use serial::*;

pub fn main() {
    ch559_initialize();
    pwm1_init();
    pwm1_duty(25u8, 100u8);

    adc_init();
    let v: u16 = adc_get(2u8);
    serial_print("ADC:");
    serial_print_hex_u8((v >> 8u16) as u8);
    serial_print_hex_u8((v & 0xFFu16) as u8);
    serial_println("");

    pwm1_enable(false);
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/pwm1.aun",
            "src/adc.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "pwm_adc_test", harness, release);
            let mut sim = Simulator::new();
            sim.load_intel_hex(&out.intel_hex, true).expect("load hex");
            sim.peripherals.adc.set_channel_raw(2, 0x04D2); // 1234 (11-bit)
            let _outcome = sim.run(RunConfig {
                max_cycles: Some(2_000_000),
                stop_on_halt: true,
                ..Default::default()
            });
            let tx = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
            assert!(
                tx.contains("ADC:04d2"),
                "pwm/adc test (release={release}) missing ADC:04d2 in UART0:\n{tx}"
            );
            assert_eq!(sim.peripherals.timers.pwm_cycle, 100);
            assert_eq!(sim.peripherals.timers.pwm_data, 25);
            assert_eq!(sim.peripherals.timers.pwm_ctrl & 0x08, 0);
        }
    }

    #[test]
    fn phase2_flash_read_write_on_sim559() {
        let harness = r#"
use ch559::*;
use flash::*;
use serial::*;

static mut WR_BUF: [u8; 4] in XData = [0x11u8, 0x22u8, 0x33u8, 0x44u8];
static mut RD_BUF: [u8; 4] in XData = [0u8; 4];

pub fn main() {
    ch559_initialize();

    let ok_init: bool = flash_init(0xCAFE_BABEu32, true);
    let reject_hdr: bool = !flash_write(0u16, &WR_BUF);
    let ok_wr: bool = flash_write(4u16, &WR_BUF);
    let ok_rd: bool = flash_read(4u16, &mut RD_BUF);

    if ok_init && reject_hdr && ok_wr && ok_rd
        && RD_BUF[0] == 0x11u8
        && RD_BUF[1] == 0x22u8
        && RD_BUF[2] == 0x33u8
        && RD_BUF[3] == 0x44u8
    {
        serial_println("FLASH:PASS");
    } else {
        serial_println("FLASH:FAIL");
    }
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/flash.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "flash_test", harness, release);
            let (_sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 5_000_000);
            assert!(
                tx.contains("FLASH:PASS"),
                "flash test (release={release}) failed:\n{tx}"
            );
        }
    }

    #[test]
    fn phase2_led_modes_on_sim559() {
        let harness = r#"
use ch559::*;
use gpio::*;
use led::*;
use serial::*;

pub fn main() {
    ch559_initialize();
    led_init(1u8, 5u8, Level::High);

    led_mode(LedMode::On);
    led_poll();
    let on_lvl: Level = digital_read(1u8, 5u8);

    led_mode(LedMode::Off);
    led_poll();
    let off_lvl: Level = digital_read(1u8, 5u8);

    if on_lvl == Level::High && off_lvl == Level::Low {
        serial_println("LED:PASS");
    } else {
        serial_println("LED:FAIL");
    }
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/gpio.aun",
            "src/timer3.aun",
            "src/led.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "led_test", harness, release);
            let (_sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 2_000_000);
            assert!(
                tx.contains("LED:PASS"),
                "led test (release={release}) failed:\n{tx}"
            );
        }
    }

    #[test]
    fn phase2_i2c_host_example_matches_sdcc_on_sim559() {
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/gpio.aun",
            "src/timer3.aun",
            "src/i2c.aun",
            "example/i2c_host_example.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_files(&files, release);
            let mut sim = Simulator::new();
            sim.load_intel_hex(&out.intel_hex, true).expect("load hex");
            sim.add_watchpoint(WatchpointTarget::Gpio { port: 0, pin: 1 }); // SCL
            let mut scl_edges = 0usize;
            let mut halted = false;
            for _ in 0..500 {
                let outcome = sim.run(RunConfig {
                    max_cycles: Some(2_000_000),
                    stop_on_halt: true,
                    ..Default::default()
                });
                match outcome.stop_reason {
                    StopReason::Watchpoint { .. } => scl_edges += 1,
                    StopReason::HaltLoop { .. } => {
                        halted = true;
                        break;
                    }
                    other => panic!(
                        "i2c_host_example (release={release}) unexpected stop: {other:?} (scl_edges={scl_edges})"
                    ),
                }
            }
            let tx = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
            assert!(
                tx.contains("I2C Host Example"),
                "i2c_host_example (release={release}) missing banner:\n{tx}"
            );
            assert!(
                halted,
                "i2c_host_example (release={release}) did not complete all I2C transfers (scl_edges={scl_edges})"
            );
            // 7 bytes * 9 SCL pulses * 2 edges + START/STOP/Repeated-START > 100 edges
            assert!(
                scl_edges >= 100,
                "expected >= 100 SCL edges across 3 I2C transactions, got {scl_edges}"
            );
            if release {
                print_aun_metrics("i2c_host_example", &out, Some(sim.cpu.cycles));
                eprintln!("  SCL edges={scl_edges}");
            }
        }

        let sdcc_ihx = repo_root().join("example/build/i2c_host_example.ihx");
        if let Ok(hex) = std::fs::read_to_string(&sdcc_ihx) {
            let rom_bytes = intel_hex_code_bytes(&hex);
            let (_sim, tx, cycles) = run_hex_uart0(&hex, 2_000_000);
            assert!(tx.contains("I2C Host Example"));
            eprintln!("[SDCC baseline] i2c_host_example: ROM={rom_bytes} B, sim559 cycles={cycles}");
        }
    }

    #[test]
    fn phase2_i2c_device_example_boots_on_sim559() {
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/gpio.aun",
            "src/timer3.aun",
            "src/i2c.aun",
            "example/i2c_device_example.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_files(&files, release);
            let (mut sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 500_000);
            assert!(
                tx.contains("I2C Device Example"),
                "i2c_device_example (release={release}) missing banner:\n{tx}"
            );
            // GPIO_IE (0xCF) should have bIE_IO_EDGE (0x80) | bIE_RXD0_LO (0x01)
            let gpio_ie = sim.peripherals.read_sfr(0xCF, false, &sim.memory);
            assert_eq!(
                gpio_ie & 0x81,
                0x81,
                "expected GPIO_IE to enable edge + RXD0_LO (GPIO_IE=0x{gpio_ie:02X})"
            );
            if release {
                print_aun_metrics("i2c_device_example", &out, None);
            }
        }

        let sdcc_ihx = repo_root().join("example/build/i2c_device_example.ihx");
        if let Ok(hex) = std::fs::read_to_string(&sdcc_ihx) {
            let rom_bytes = intel_hex_code_bytes(&hex);
            let (_sim, tx, _cycles) = run_hex_uart0(&hex, 500_000);
            assert!(tx.contains("I2C Device Example"));
            eprintln!("[SDCC baseline] i2c_device_example: ROM={rom_bytes} B");
        }
    }

    fn usb_step_transfer(
        sim: &mut Simulator,
        token: UsbToken,
        ep: u8,
        data: &[u8],
    ) -> sim559::peripherals::usb::UsbDeviceTransferOutcome {
        let out = sim.peripherals.usb.device_transfer(
            sim.cpu.cycles,
            token,
            ep,
            data,
            &mut sim.memory.xram,
        );
        sim.run(RunConfig {
            max_cycles: Some(50_000),
            stop_on_halt: false,
            ..Default::default()
        });
        out
    }

    fn run_cdc_enumeration_and_echo(hex: &str, label: &str) -> u64 {
        let mut sim = Simulator::new();
        sim.load_intel_hex(hex, true).expect("load cdc hex");
        // Boot & print banner
        sim.run(RunConfig {
            max_cycles: Some(500_000),
            stop_on_halt: false,
            ..Default::default()
        });
        let tx_boot = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
        assert!(
            tx_boot.contains("CDC Example"),
            "{label}: missing CDC Example banner:\n{tx_boot}"
        );

        // 1. USB Bus Reset
        sim.peripherals.usb.trigger_bus_reset(sim.cpu.cycles);
        sim.run(RunConfig {
            max_cycles: Some(50_000),
            stop_on_halt: false,
            ..Default::default()
        });

        // 2. GET_DESCRIPTOR (Device, 18 bytes)
        let setup_dev = [0x80u8, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00];
        let r = usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_dev);
        assert_eq!(r.handshake, "ACK", "{label}: SETUP GET_DESCRIPTOR(Device)");
        let r_in = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_in.handshake, "ACK", "{label}: IN Device desc");
        assert_eq!(r_in.tx_data.len(), 18, "{label}: Device desc length");
        assert_eq!(&r_in.tx_data[8..10], &[0x83, 0x04], "{label}: idVendor 0x0483");
        assert_eq!(&r_in.tx_data[10..12], &[0xC0, 0x16], "{label}: idProduct 0x16C0");
        let r_st = usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]);
        assert_eq!(r_st.handshake, "ACK", "{label}: Status OUT Device desc");

        // 3. GET_DESCRIPTOR (Configuration, 67 bytes = 64 + 3 multi-packet)
        let setup_cfg = [0x80u8, 0x06, 0x00, 0x02, 0x00, 0x00, 0x43, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_cfg).handshake, "ACK");
        let r_c1 = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_c1.handshake, "ACK", "{label}: Config desc packet 1");
        assert_eq!(r_c1.tx_data.len(), 64);
        let r_c2 = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_c2.handshake, "ACK", "{label}: Config desc packet 2");
        assert_eq!(r_c2.tx_data.len(), 3);
        assert_eq!(r_c1.tx_data[2], 67, "{label}: wTotalLength=67");
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]).handshake, "ACK");

        // 4. GET_DESCRIPTOR (String 2 = "CDC Example")
        let setup_str2 = [0x80u8, 0x06, 0x02, 0x03, 0x09, 0x04, 0x40, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_str2).handshake, "ACK");
        let r_s2 = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_s2.handshake, "ACK", "{label}: String 2 desc");
        assert_eq!(r_s2.tx_data.len(), 24, "{label}: String 2 UTF-16LE length");
        assert_eq!(r_s2.tx_data[2], b'C');
        assert_eq!(r_s2.tx_data[4], b'D');
        assert_eq!(r_s2.tx_data[6], b'C');
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]).handshake, "ACK");

        // 5. SET_ADDRESS (5)
        let setup_addr = [0x00u8, 0x05, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_addr).handshake, "ACK");
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::In, 0, &[]).handshake, "ACK");
        assert_eq!(sim.peripherals.usb.dev_ad & 0x7F, 5, "{label}: USB_DEV_AD=5");

        // 6. SET_CONFIGURATION (1)
        let setup_setcfg = [0x00u8, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_setcfg).handshake, "ACK");
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::In, 0, &[]).handshake, "ACK");

        // 7. CDC GET_LINE_CODING (115200 8N1)
        let setup_lc = [0xA1u8, 0x21, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_lc).handshake, "ACK");
        let r_lc = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_lc.handshake, "ACK", "{label}: GET_LINE_CODING");
        assert_eq!(r_lc.tx_data, vec![0x00, 0xC2, 0x01, 0x00, 0, 0, 8]);
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]).handshake, "ACK");

        // 8. Bulk OUT EP2 ("Hello") -> echo back on Bulk IN EP3
        let r_out = usb_step_transfer(&mut sim, UsbToken::Out, 2, b"Hello");
        assert_eq!(r_out.handshake, "ACK", "{label}: Bulk OUT EP2");
        // Give firmware time to log via UART0 and queue EP3 IN response
        sim.run(RunConfig {
            max_cycles: Some(300_000),
            stop_on_halt: false,
            ..Default::default()
        });
        let r_echo = usb_step_transfer(&mut sim, UsbToken::In, 3, &[]);
        assert_eq!(r_echo.handshake, "ACK", "{label}: Bulk IN EP3 echo");
        assert_eq!(r_echo.tx_data, b"Hello", "{label}: Bulk echo payload");

        let tx_end = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
        assert!(
            tx_end.contains("recv: 48, 5"),
            "{label}: missing UART0 recv log:\n{tx_end}"
        );
        sim.cpu.cycles
    }

    #[test]
    fn phase3_cdc_example_enumerates_and_echoes_on_sim559() {
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/usb/usb.aun",
            "src/usb/usb_device.aun",
            "src/usb/cdc_device.aun",
            "example/cdc_example.aun",
        ];

        for release in [false, true] {
            let out = compile_aun_files(&files, release);
            let cycles = run_cdc_enumeration_and_echo(
                &out.intel_hex,
                if release { "Aun --release" } else { "Aun --debug" },
            );
            if release {
                print_aun_metrics("cdc_example", &out, Some(cycles));
            }
        }

        let sdcc_ihx = repo_root().join("example/build/cdc_example.ihx");
        if let Ok(hex) = std::fs::read_to_string(&sdcc_ihx) {
            let rom_bytes = intel_hex_code_bytes(&hex);
            let cycles = run_cdc_enumeration_and_echo(&hex, "SDCC baseline");
            eprintln!("[SDCC baseline] cdc_example: ROM={rom_bytes} B, sim559 cycles={cycles}");
        }
    }
}
