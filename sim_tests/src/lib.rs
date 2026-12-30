#[cfg(test)]
mod tests {
    use aun_mcs51::{CompileOptions, Mcs51Output, compile_mcs51};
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

    fn run_aes_with_compute_cycles(hex: &str, max_cycles: u64) -> (String, u64, u64) {
        let mut sim = Simulator::new();
        sim.load_intel_hex(hex, true).expect("load aes hex");
        sim.add_watchpoint(WatchpointTarget::Sfr {
            address: 0x99, // SBUF
            on_read: false,
            on_write: true,
        });
        let mut t_aes_start: Option<u64> = None;
        let mut t_aes_end: Option<u64> = None;
        loop {
            let remaining = max_cycles.saturating_sub(sim.cpu.cycles);
            if remaining == 0 {
                break;
            }
            let outcome = sim.run(RunConfig {
                max_cycles: Some(remaining),
                stop_on_halt: true,
                ..Default::default()
            });
            match outcome.stop_reason {
                StopReason::Watchpoint { .. } => {
                    let log = &sim.peripherals.uart0.tx_log;
                    if t_aes_start.is_none() {
                        if log.ends_with(b"C.1)\r\n") || log.ends_with(b"C.1)\n") {
                            t_aes_start = Some(sim.cpu.cycles);
                        }
                    } else if t_aes_end.is_none() {
                        t_aes_end = Some(sim.cpu.cycles);
                    }
                }
                _ => break,
            }
        }
        let tx = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
        let compute = match (t_aes_start, t_aes_end) {
            (Some(s), Some(e)) => e.saturating_sub(s),
            _ => 0,
        };
        (tx, sim.cpu.cycles, compute)
    }

    fn measure_tmr0_isr_cycles(hex: &str, max_cycles: u64) -> (u64, u64, usize) {
        let mut sim = Simulator::new();
        sim.load_intel_hex(hex, true).expect("load i2c hex");
        let tmr0_entry = resolve_irq_entry(&sim, 0x000B);
        let mut in_tmr0 = false;
        let mut isr_cycles: u64 = 0;
        let mut isr_count: usize = 0;
        while sim.cpu.cycles < max_cycles {
            let pc_before = sim.cpu.pc;
            let op_before = sim.memory.read_code(pc_before);
            let (cyc, stop) = sim.step_one(true);
            if !in_tmr0 && (pc_before == tmr0_entry || sim.cpu.pc == tmr0_entry) {
                in_tmr0 = true;
                isr_count += 1;
            }
            if in_tmr0 {
                isr_cycles += cyc as u64;
                if op_before == 0x32 {
                    // RETI
                    in_tmr0 = false;
                }
            }
            if matches!(stop, Some(StopReason::HaltLoop { .. })) {
                break;
            }
        }
        (sim.cpu.cycles, isr_cycles, isr_count)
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
            let (tx, cycles, aes_cycles) = run_aes_with_compute_cycles(&out.intel_hex, 2_000_000);
            for line in expected_lines {
                assert!(
                    tx.contains(line),
                    "aes_example (release={release}) missing `{line}` in UART0 output:\n{tx}"
                );
            }
            if release {
                print_aun_metrics("aes_example", &out, Some(cycles));
                eprintln!("  pure AES-128 compute cycles (excl. UART0 wait)={aes_cycles}");
            }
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

#[space(XData)]
static mut WR_BUF: [u8; 4] = [0x11u8, 0x22u8, 0x33u8, 0x44u8];
#[space(XData)]
static mut RD_BUF: [u8; 4] = [0u8; 4];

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
                let (_tot, isr_cyc, isr_cnt) = measure_tmr0_isr_cycles(&out.intel_hex, 2_000_000);
                print_aun_metrics("i2c_host_example", &out, Some(sim.cpu.cycles));
                eprintln!(
                    "  SCL edges={scl_edges}, pure Timer0 ISR cycles={isr_cyc} ({isr_cnt} IRQs, {:.1} cyc/IRQ)",
                    isr_cyc as f64 / isr_cnt.max(1) as f64
                );
            }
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
    }

    fn run_hid_enumeration_and_report(hex: &str, label: &str) -> u64 {
        let mut sim = Simulator::new();
        sim.load_intel_hex(hex, true).expect("load hid hex");
        sim.run(RunConfig {
            max_cycles: Some(500_000),
            stop_on_halt: false,
            ..Default::default()
        });
        let tx_boot = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
        assert!(
            tx_boot.contains("HID Example"),
            "{label}: missing HID Example banner:\n{tx_boot}"
        );

        // 1. Bus Reset
        sim.peripherals.usb.trigger_bus_reset(sim.cpu.cycles);
        sim.run(RunConfig {
            max_cycles: Some(50_000),
            stop_on_halt: false,
            ..Default::default()
        });

        // 2. GET_DESCRIPTOR (Device, 18B: VID 0x0CA3, PID 0x0024)
        let setup_dev = [0x80u8, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_dev).handshake, "ACK");
        let r_dev = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_dev.handshake, "ACK", "{label}: Device desc");
        assert_eq!(r_dev.tx_data.len(), 18);
        assert_eq!(&r_dev.tx_data[8..10], &[0xA3, 0x0C], "{label}: idVendor 0x0CA3");
        assert_eq!(&r_dev.tx_data[10..12], &[0x24, 0x00], "{label}: idProduct 0x0024");
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]).handshake, "ACK");

        // 3. GET_DESCRIPTOR (Configuration, 41B)
        let setup_cfg = [0x80u8, 0x06, 0x00, 0x02, 0x00, 0x00, 0x29, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_cfg).handshake, "ACK");
        let r_cfg = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_cfg.handshake, "ACK", "{label}: Config desc");
        assert_eq!(r_cfg.tx_data.len(), 41);
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]).handshake, "ACK");

        // 4. GET_DESCRIPTOR (HID Report Descriptor, 101B = 64 + 37 multi-packet)
        let setup_rpt = [0x81u8, 0x06, 0x00, 0x22, 0x00, 0x00, 0x65, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_rpt).handshake, "ACK");
        let r_r1 = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_r1.handshake, "ACK", "{label}: HID Report desc packet 1");
        assert_eq!(r_r1.tx_data.len(), 64);
        assert_eq!(&r_r1.tx_data[0..4], &[0x05, 0x01, 0x09, 0x04]);
        let r_r2 = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_r2.handshake, "ACK", "{label}: HID Report desc packet 2");
        assert_eq!(r_r2.tx_data.len(), 37);
        assert_eq!(&r_r2.tx_data[35..37], &[0xC0, 0xC0]);
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]).handshake, "ACK");

        // 5. SET_ADDRESS (3) & SET_CONFIGURATION (1)
        let setup_addr = [0x00u8, 0x05, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_addr).handshake, "ACK");
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::In, 0, &[]).handshake, "ACK");
        assert_eq!(sim.peripherals.usb.dev_ad & 0x7F, 3);

        let setup_setcfg = [0x00u8, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_setcfg).handshake, "ACK");
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::In, 0, &[]).handshake, "ACK");

        // 6. HID GET_REPORT (8 bytes)
        let setup_getrpt = [0xA1u8, 0x01, 0x00, 0x01, 0x00, 0x00, 0x08, 0x00];
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Setup, 0, &setup_getrpt).handshake, "ACK");
        let r_gr = usb_step_transfer(&mut sim, UsbToken::In, 0, &[]);
        assert_eq!(r_gr.handshake, "ACK", "{label}: HID GET_REPORT");
        assert_eq!(r_gr.tx_data, vec![0u8; 8]);
        assert_eq!(usb_step_transfer(&mut sim, UsbToken::Out, 0, &[]).handshake, "ACK");

        // 7. Interrupt IN EP1 (8-byte controller report)
        sim.run(RunConfig {
            max_cycles: Some(50_000),
            stop_on_halt: false,
            ..Default::default()
        });
        let r_ep1 = usb_step_transfer(&mut sim, UsbToken::In, 1, &[]);
        assert_eq!(r_ep1.handshake, "ACK", "{label}: Interrupt IN EP1");
        assert_eq!(r_ep1.tx_data, vec![0u8; 8]);

        sim.cpu.cycles
    }

    #[test]
    fn phase4_hid_example_enumerates_and_reports_on_sim559() {
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/usb/usb.aun",
            "src/usb/usb_device.aun",
            "src/usb/hid_device.aun",
            "example/hid_example.aun",
        ];

        for release in [false, true] {
            let out = compile_aun_files(&files, release);
            let cycles = run_hid_enumeration_and_report(
                &out.intel_hex,
                if release { "Aun --release" } else { "Aun --debug" },
            );
            if release {
                print_aun_metrics("hid_example", &out, Some(cycles));
            }
        }
    }

    #[test]
    fn phase4_usb_host_init_and_poll_on_sim559() {
        let harness = r#"
use ch559::*;
use serial::*;
use usb_host::*;

pub fn main() {
    ch559_initialize();
    usb_host_init(USE_HUB0 | USE_HUB1);
    serial_println("USB_HOST:INIT");

    let mut ev: UsbHostEvent = UsbHostEvent { .. };
    let mut i: u16 = 0u16;
    while i < 100u16 {
        let _got: bool = usb_host_poll_event(&mut ev);
        i = i +% 1u16;
    }
    if usb_host_idle() {
        serial_println("USB_HOST:IDLE");
    }
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/timer3.aun",
            "src/usb/usb.aun",
            "src/usb/usb_host.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "usb_host_smoke", harness, release);
            let (mut sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 2_000_000);
            assert!(
                tx.contains("USB_HOST:INIT") && tx.contains("USB_HOST:IDLE"),
                "usb_host smoke (release={release}) failed:\n{tx}"
            );
            // Verify host mode & SOF enabled
            let usb_ctrl = sim.peripherals.read_sfr(0xE2, false, &sim.memory);
            assert_ne!(usb_ctrl & 0x80, 0, "expected bUC_HOST_MODE set");
            if release {
                print_aun_metrics("usb_host_smoke", &out, None);
            }
        }
    }

    #[test]
    fn phase4_usb_host_weak_log_hooks_on_sim559() {
        let harness = r#"
use ch559::*;
use serial::*;
use usb_host::*;

#[space(Data)]
static mut SEEN_MASK: u8 = 0u8;
#[space(XData)]
static mut DUMMY_BUF: [u8; 4] = [0xAAu8, 0xBBu8, 0xCCu8, 0xDDu8];

#[override(usb_host_log_send)]
fn on_send(ep: u8, pid: u8, size: u8, buf: &[u8]) {
    if ep == 1u8 && pid == 0x0Du8 && size == 4u8 && buf[0] == 0xAAu8 {
        SEEN_MASK = SEEN_MASK | 0x01u8;
    }
}

#[override(usb_host_log_recv)]
fn on_recv(ep: u8, pid: u8, size: u8, buf: &[u8]) {
    if ep == 2u8 && pid == 0x09u8 && size == 2u8 && buf[1] == 0xBBu8 {
        SEEN_MASK = SEEN_MASK | 0x02u8;
    }
}

#[override(usb_host_log_stall)]
fn on_stall() {
    SEEN_MASK = SEEN_MASK | 0x04u8;
}

#[override(usb_host_log_nak)]
fn on_nak() {
    SEEN_MASK = SEEN_MASK | 0x08u8;
}

pub fn main() {
    ch559_initialize();
    usb_host_init(USE_HUB0 | USE_HUB1);

    usb_host_log_send(1u8, 0x0Du8, 4u8, &DUMMY_BUF);
    usb_host_log_recv(2u8, 0x09u8, 2u8, &DUMMY_BUF);
    usb_host_log_stall();
    usb_host_log_nak();

    if SEEN_MASK == 0x0Fu8 {
        serial_println("WEAK_HOOKS:PASS");
    } else {
        serial_println("WEAK_HOOKS:FAIL");
    }
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/timer3.aun",
            "src/usb/usb.aun",
            "src/usb/usb_host.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "usb_host_weak_hooks", harness, release);
            let (_sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 500_000);
            assert!(
                tx.contains("WEAK_HOOKS:PASS"),
                "usb_host weak hooks (release={release}) failed:\n{tx}"
            );
        }
    }

    #[test]
    fn phase4_hid_host_stack_and_parsers_on_sim559() {
        let harness = r#"
use ch559::*;
use hid::*;
use hid_dualshock3::*;
use hid_guncon3::*;
use hid_keyboard::*;
use hid_switch::*;
use hid_types::*;
use hid_xbox::*;
use serial::*;
use usb::*;
use usb_host::*;

// Standard gamepad HID report descriptor (101B MD mini style)
const SAMPLE_RPT_DESC: [u8; 101] = [
    0x05u8, 0x01u8, 0x09u8, 0x04u8, 0xA1u8, 0x01u8, 0xA1u8, 0x02u8,
    0x75u8, 0x08u8, 0x95u8, 0x05u8, 0x15u8, 0x00u8, 0x26u8, 0xFFu8,
    0x00u8, 0x35u8, 0x00u8, 0x46u8, 0xFFu8, 0x00u8, 0x09u8, 0x30u8,
    0x09u8, 0x30u8, 0x09u8, 0x30u8, 0x09u8, 0x30u8, 0x09u8, 0x31u8,
    0x81u8, 0x02u8, 0x75u8, 0x04u8, 0x95u8, 0x01u8, 0x25u8, 0x07u8,
    0x46u8, 0x3Bu8, 0x01u8, 0x65u8, 0x14u8, 0x09u8, 0x00u8, 0x81u8,
    0x42u8, 0x65u8, 0x00u8, 0x75u8, 0x01u8, 0x95u8, 0x0Au8, 0x25u8,
    0x01u8, 0x45u8, 0x01u8, 0x05u8, 0x09u8, 0x19u8, 0x01u8, 0x29u8,
    0x0Au8, 0x81u8, 0x02u8, 0x06u8, 0x00u8, 0xFFu8, 0x75u8, 0x01u8,
    0x95u8, 0x0Au8, 0x25u8, 0x01u8, 0x45u8, 0x01u8, 0x09u8, 0x01u8,
    0x81u8, 0x02u8, 0xC0u8, 0xA1u8, 0x02u8, 0x75u8, 0x08u8, 0x95u8,
    0x04u8, 0x46u8, 0xFFu8, 0x00u8, 0x26u8, 0xFFu8, 0x00u8, 0x09u8,
    0x02u8, 0x91u8, 0x02u8, 0xC0u8, 0xC0u8,
];

#[space(XData)]
static mut RPT_TMP: [u8; 101] = [0u8; 101];
#[space(XData)]
static mut GC3_PKT: [u8; 15] = [
    0x10u8, 0x20u8, 0x30u8, 0x40u8, 0x50u8, 0x60u8, 0x70u8, 0x80u8,
    0x90u8, 0xA0u8, 0xB0u8, 0xC0u8, 0xD0u8, 0xE0u8, 0x55u8,
];

pub fn main() {
    ch559_initialize();
    hid_init(USE_HUB0 | USE_HUB1);

    let mut ev: HidEvent = HidEvent { .. };
    let _got: bool = hid_poll_event(&mut ev);

    // 1. Verify HID Report Descriptor parser
    let mut i: u16 = 0u16;
    while i < 101u16 {
        RPT_TMP[i] = SAMPLE_RPT_DESC[i];
        i = i +% 1u16;
    }
    HID_INFO_0.dev_type = HID_TYPE_UNKNOWN;
    hid_parse_report_desc(&mut HID_INFO_0, &RPT_TMP, 101u16);
    if HID_INFO_0.dev_type == HID_TYPE_GENERIC
        && HID_INFO_0.report_size == 64u16
        && HID_INFO_0.axis[0] == 24u16
        && HID_INFO_0.axis[1] == 32u16
        && HID_INFO_0.button[0] == 44u16
    {
        serial_println("RPT_PARSE:PASS");
    } else {
        serial_println("RPT_PARSE:FAIL");
    }

    // 2. Verify controller detection helpers (Xbox 360 / Switch / Keyboard)
    let mut uinfo: UsbInfo = UsbInfo {
        dev_class: 0u8, subclass: 0u8, protocol: 0u8,
        vid: 0u16, pid: 0u16, bcd_device: 0u16, ep_max_packet_size: 0u16,
        ep_out: 0u8, ep_in: 0u8, drv_state: 0u8, cmd_count: 0u8,
        intf_no: 0u8, tick: 0u16, wait: 0u16, get_report_value: 0u16, get_report_length: 0u8,
    };
    let ok_xbox: bool = hid_xbox_check_device_desc(&mut HID_INFO_1, 0x045Eu16, 0x028Eu16, 0u8, 0u8, 0u8)
        && HID_INFO_1.dev_type == HID_TYPE_XBOX_360
        && hid_xbox_initialize(&mut HID_INFO_1, &mut uinfo)
        && HID_INFO_1.report_size == 160u16;
    let ok_sw: bool = hid_switch_check_device_desc(&mut HID_INFO_1, &mut uinfo, 0x057Eu16, 0x2009u16)
        && HID_INFO_1.dev_type == HID_TYPE_SWITCH
        && hid_switch_initialize(&mut HID_INFO_1)
        && HID_INFO_1.report_id == 0x30u8;
    let ok_kb: bool = hid_keyboard_check_device_desc(&mut HID_INFO_1, USB_CLASS_HID, USB_HID_SUBCLASS_BOOT, USB_HID_PROTOCOL_KEYBOARD)
        && hid_keyboard_initialize(&mut HID_INFO_1)
        && HID_INFO_1.report_size == 8u16;
    let ok_ds3: bool = hid_dualshock3_check_device_desc(&mut HID_INFO_1, &mut uinfo, 0x054Cu16, 0x0268u16)
        && HID_INFO_1.dev_type == HID_TYPE_PS3;

    // 3. Verify GunCon3 decode runs cleanly and transforms payload
    let before0: u8 = GC3_PKT[0];
    hid_guncon3_decode(&mut GC3_PKT);
    let ok_gc3: bool = GC3_PKT[0] != before0;

    if ok_xbox && ok_sw && ok_kb && ok_ds3 && ok_gc3 {
        serial_println("HID_DRIVERS:PASS");
    } else {
        serial_println("HID_DRIVERS:FAIL");
    }
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/timer3.aun",
            "src/usb/usb.aun",
            "src/usb/usb_host.aun",
            "src/usb/hid/hid_types.aun",
            "src/usb/hid/hid_keyboard.aun",
            "src/usb/hid/hid_mouse.aun",
            "src/usb/hid/hid_dualshock3.aun",
            "src/usb/hid/hid_guncon3.aun",
            "src/usb/hid/hid_switch.aun",
            "src/usb/hid/hid_xbox.aun",
            "src/usb/hid/hid.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "hid_host_stack_test", harness, release);
            let (_sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 3_000_000);
            for expected in ["RPT_PARSE:PASS", "HID_DRIVERS:PASS"] {
                assert!(
                    tx.contains(expected),
                    "hid_host_stack (release={release}) missing `{expected}`:\n{tx}"
                );
            }
            if release {
                print_aun_metrics("hid_host_stack_test", &out, None);
            }
        }
    }

    #[test]
    fn phase5_ble_protocol_units_on_sim559() {
        let harness = r#"
use aes::*;
use att::*;
use ch559::*;
use hci::*;
use l2cap::*;
use serial::*;
use smp::*;

#[space(XData)]
static mut BUF_A: [u8; 64] = [0u8; 64];
#[space(XData)]
static mut BUF_B: [u8; 64] = [0u8; 64];
#[space(XData)]
static mut ATT_STORE: [u8; 32] = [
    0x00u8, 0x18u8, // Primary service 0x1800
    0x12u8, 0x34u8, // Read-only value
    0x00u8, 0x00u8, // Encrypted writable value
    0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
    0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
    0u8, 0u8, 0u8, 0u8, 0u8, 0u8,
];
#[space(XData)]
static mut ATT_DB: [BleAttr; 3] = [
    BleAttr { handle: 1u16, type_uuid: 0x2800u16, val_off: 0u16, val_len: 2u8, flags: 0u8 },
    BleAttr { handle: 2u16, type_uuid: 0x2A00u16, val_off: 2u16, val_len: 2u8, flags: 0u8 },
    BleAttr { handle: 3u16, type_uuid: 0x2A4Du16, val_off: 4u16, val_len: 2u8, flags: 0x03u8 },
];
#[space(XData)]
static mut SMP_SESS: SmpSession = SmpSession {
    jw_mode: true,
    ..
};

pub fn main() {
    ch559_initialize();

    // 1. HCI unit checks
    let n_rst: u8 = hci_cmd_reset(&mut BUF_A);
    let ok_rst: bool = n_rst == 3u8 && BUF_A[0] == 0x03u8 && BUF_A[1] == 0x0Cu8 && BUF_A[2] == 0u8;
    let n_adv: u8 = hci_cmd_le_set_adv_params(&mut BUF_A, 0x00A0u16);
    let ok_adv: bool = n_adv == 18u8 && BUF_A[0] == 0x06u8 && BUF_A[1] == 0x20u8 && BUF_A[3] == 0xA0u8;
    BUF_B[0] = HCI_EVT_COMMAND_COMPLETE;
    BUF_B[1] = 4u8;
    BUF_B[2] = 1u8;
    BUF_B[3] = 0x03u8;
    BUF_B[4] = 0x0Cu8;
    BUF_B[5] = 0x00u8;
    let mut op: u16 = 0u16;
    let mut st: u8 = 0xFFu8;
    let ok_cc: bool = hci_parse_cmd_complete(&BUF_B, 6u8, &mut op, &mut st)
        && op == HCI_OPCODE_RESET
        && st == 0u8;
    if ok_rst && ok_adv && ok_cc {
        serial_println("HCI:PASS");
    } else {
        serial_println("HCI:FAIL");
    }

    // 2. L2CAP build + parse round-trip
    BUF_A[0] = 0xAAu8;
    BUF_A[1] = 0xBBu8;
    BUF_A[2] = 0xCCu8;
    let l2_len: u16 = l2cap_build(&mut BUF_B, 0x0040u16, L2CAP_CID_ATT, &BUF_A, 3u16);
    let mut pkt: L2capPkt = L2capPkt { handle: 0u16, cid: 0u16, payload_off: 0u16, payload_len: 0u16 };
    let ok_l2: bool = l2_len == 11u16
        && l2cap_parse(&BUF_B, l2_len, &mut pkt)
        && pkt.handle == 0x0040u16
        && pkt.cid == L2CAP_CID_ATT
        && pkt.payload_len == 3u16
        && BUF_B[pkt.payload_off] == 0xAAu8
        && BUF_B[pkt.payload_off +% 2u16] == 0xCCu8;
    if ok_l2 {
        serial_println("L2CAP:PASS");
    } else {
        serial_println("L2CAP:FAIL");
    }

    // 3. ATT dispatch: MTU, READ_BY_GROUP_TYPE, READ (plain & encrypted), WRITE
    BUF_A[0] = ATT_OP_EXCHANGE_MTU_REQ;
    BUF_A[1] = 23u8;
    BUF_A[2] = 0u8;
    let r_mtu: u8 = att_dispatch(&ATT_DB, 3u8, &mut ATT_STORE, 23u8, false, &BUF_A, 3u8, &mut BUF_B, 64u8);
    let ok_mtu: bool = r_mtu == 3u8 && BUF_B[0] == ATT_OP_EXCHANGE_MTU_RSP && BUF_B[1] == 23u8;

    BUF_A[0] = ATT_OP_READ_BY_GROUP_TYPE_REQ;
    BUF_A[1] = 1u8; BUF_A[2] = 0u8;
    BUF_A[3] = 0xFFu8; BUF_A[4] = 0xFFu8;
    BUF_A[5] = 0x00u8; BUF_A[6] = 0x28u8;
    let r_grp: u8 = att_dispatch(&ATT_DB, 3u8, &mut ATT_STORE, 23u8, false, &BUF_A, 7u8, &mut BUF_B, 64u8);
    let ok_grp: bool = r_grp == 8u8 && BUF_B[0] == ATT_OP_READ_BY_GROUP_TYPE_RSP && BUF_B[2] == 1u8 && BUF_B[4] == 3u8;

    // Read encrypted handle 3 without encryption -> ATT_ERR_INSUFFICIENT_ENCRYPTION
    BUF_A[0] = ATT_OP_READ_REQ;
    BUF_A[1] = 3u8; BUF_A[2] = 0u8;
    let r_enc_deny: u8 = att_dispatch(&ATT_DB, 3u8, &mut ATT_STORE, 23u8, false, &BUF_A, 3u8, &mut BUF_B, 64u8);
    let ok_enc_deny: bool = r_enc_deny == 5u8 && BUF_B[0] == ATT_OP_ERROR_RSP && BUF_B[4] == ATT_ERR_INSUFFICIENT_ENCRYPTION;

    // Write encrypted handle 3 with encryption -> WRITE_RSP, then read back
    BUF_A[0] = ATT_OP_WRITE_REQ;
    BUF_A[1] = 3u8; BUF_A[2] = 0u8;
    BUF_A[3] = 0x5Au8; BUF_A[4] = 0xA5u8;
    let r_wr: u8 = att_dispatch(&ATT_DB, 3u8, &mut ATT_STORE, 23u8, true, &BUF_A, 5u8, &mut BUF_B, 64u8);
    BUF_A[0] = ATT_OP_READ_REQ;
    BUF_A[1] = 3u8; BUF_A[2] = 0u8;
    let r_rd: u8 = att_dispatch(&ATT_DB, 3u8, &mut ATT_STORE, 23u8, true, &BUF_A, 3u8, &mut BUF_B, 64u8);
    let ok_rw: bool = r_wr == 1u8 && r_rd == 3u8 && BUF_B[0] == ATT_OP_READ_RSP && BUF_B[1] == 0x5Au8 && BUF_B[2] == 0xA5u8;

    if ok_mtu && ok_grp && ok_enc_deny && ok_rw {
        serial_println("ATT:PASS");
    } else {
        serial_println("ATT:FAIL");
    }

    // 4. SMP Legacy Just Works pairing + Phase 3 key distribution + LTK lookup
    let peer_addr: [u8; 6] = [0x01u8, 0x02u8, 0x03u8, 0x04u8, 0x05u8, 0x06u8];
    let own_addr: [u8; 6] = [0x11u8, 0x22u8, 0x33u8, 0x44u8, 0x55u8, 0x66u8];
    SMP_SESS.init(&peer_addr, 0u8, &own_addr, 0u8, 0u32);

    // Pairing Request (Just Works: IO=NoInputNoOutput, bonding=1)
    BUF_A[0] = SMP_OP_PAIRING_REQUEST;
    BUF_A[1] = 0x03u8; BUF_A[2] = 0x00u8; BUF_A[3] = SMP_AUTH_BONDING;
    BUF_A[4] = 16u8; BUF_A[5] = 0x00u8; BUF_A[6] = 0x01u8;
    let r_preq: u8 = SMP_SESS.handle_pdu(&BUF_A, 7u8, &mut BUF_B, 64u8);
    let ok_preq: bool = r_preq == 7u8 && BUF_B[0] == SMP_OP_PAIRING_RESPONSE && SMP_SESS.smp_state == SmpState::AwaitingConfirm;

    // Phase 3 PDUs (Encryption Info + Master Identification) + LTK lookup
    let p3_a: u8 = SMP_SESS.next_phase3_pdu(&mut BUF_A, 64u8);
    let p3_b: u8 = SMP_SESS.next_phase3_pdu(&mut BUF_B, 64u8);
    let p3_c: u8 = SMP_SESS.next_phase3_pdu(&mut BUF_B, 64u8);
    let mut ltk_out: [u8; 16] = [0u8; 16];
    let ok_ltk: bool = p3_a == 17u8 && BUF_A[0] == SMP_OP_ENCRYPTION_INFO
        && p3_b == 11u8 && BUF_B[0] == SMP_OP_MASTER_IDENTIFICATION
        && p3_c == 0u8
        && SMP_SESS.lookup_ltk(&BUF_B[1u16..3u16], &BUF_B[3u16..11u16], &mut ltk_out);

    if ok_preq && ok_ltk {
        serial_println("SMP:PASS");
    } else {
        serial_println("SMP:FAIL");
    }
    loop {}
}
"#;
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/timer3.aun",
            "src/crypto/aes.aun",
            "src/ble/hci.aun",
            "src/ble/l2cap.aun",
            "src/ble/att.aun",
            "src/ble/smp.aun",
        ];
        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "ble_protocol_units", harness, release);
            let (_sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 3_000_000);
            for expected in ["HCI:PASS", "L2CAP:PASS", "ATT:PASS", "SMP:PASS"] {
                assert!(
                    tx.contains(expected),
                    "ble_protocol_units (release={release}) missing `{expected}`:\n{tx}"
                );
            }
            if release {
                print_aun_metrics("ble_protocol_units", &out, None);
            }
        }
    }

    #[test]
    fn phase5_ble_example_boots_and_matches_sdcc_on_sim559() {
        let files = [
            "src/ch559_target.aun",
            "src/io.aun",
            "src/ch559.aun",
            "src/serial.aun",
            "src/timer3.aun",
            "src/flash.aun",
            "src/crypto/aes.aun",
            "src/usb/usb.aun",
            "src/usb/usb_host.aun",
            "src/ble/hci.aun",
            "src/ble/l2cap.aun",
            "src/ble/att.aun",
            "src/ble/smp.aun",
            "src/usb/ble/ble_peripheral.aun",
            "src/usb/ble/ble_hid_peripheral.aun",
            "example/ble_example.aun",
        ];

        for release in [false, true] {
            let out = compile_aun_files(&files, release);
            let (mut sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 2_000_000);
            assert!(
                tx.contains("BLE Example: chlib example"),
                "ble_example (release={release}) missing banner:\n{tx}"
            );
            // Verify USB host mode enabled (UHUB1)
            let usb_ctrl = sim.peripherals.read_sfr(0xE2, false, &sim.memory);
            assert_ne!(
                usb_ctrl & 0x80,
                0,
                "ble_example (release={release}): expected bUC_HOST_MODE set"
            );
            if release {
                print_aun_metrics("ble_example", &out, None);
            }
        }
    }

    #[test]
    fn phase2_i2c_device_weak_hooks_and_exclusive_gpio_on_sim559() {
        use sim559::peripherals::gpio::PinDrive;

        let harness = r#"
use ch559::*;
use gpio::*;
use i2c::*;
use io::*;
use serial::*;
use timer3::*;

#[owned_by(Gpio)]
#[space(Data)]
static mut USER_IRQ_COUNT: u8 = 0u8;
#[owned_by(Gpio)]
#[space(Data)]
static mut DEV_ADDR_CUR: u8 = 0u8;
#[owned_by(Gpio)]
#[space(Data)]
static mut DEV_REG: u8 = 0u8;

#[override(i2c_gpio_user_isr)]
#[requires(di)]
fn on_user_gpio() {
    USER_IRQ_COUNT = USER_IRQ_COUNT +% 1u8;
    io_out(P2, USER_IRQ_COUNT);
}

#[override(i2c_dev_on_start)]
#[requires(di)]
fn on_i2c_start(addr: u8, _dir: I2cDir) -> bool {
    if addr != 0x58u8 && addr != 0x08u8 {
        return false;
    }
    DEV_ADDR_CUR = addr;
    true
}

#[override(i2c_dev_on_write)]
#[requires(di)]
fn on_i2c_write(data: u8) -> bool {
    if DEV_ADDR_CUR == 0x58u8 {
        DEV_REG = data;
    }
    true
}

#[override(i2c_dev_on_read)]
#[requires(di)]
fn on_i2c_read(out: &mut u8) -> bool {
    if DEV_ADDR_CUR == 0x08u8 {
        *out = 0xA5u8;
        return true;
    }
    *out = 0x10u8 +% DEV_REG;
    DEV_REG = DEV_REG +% 1u8;
    true
}

#[override(i2c_dev_on_end)]
#[requires(di)]
fn on_i2c_end() {}

pub fn main() {
    ch559_initialize();
    timer3_tick_init();
    pin_mode(1u8, 4u8, PinMode::InputPullup);
    for b in 0u8..8u8 {
        pin_mode(2u8, b as| u8 in 0..=7, PinMode::Output);
    }
    io_out(P2, 0u8);
    let _ok: bool = i2c_init_device(I2cSda::P0_2, 0u8, 0xFFu8);
    // 100ms exclusive window (1600 ticks @ 16kHz)
    i2c_device_set_exclusive_raw(1600u16);
    i2c_update_interrupt(B_IE_P1_4_LO);
    serial_println("I2C_HOOKS:READY");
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
            "src/i2c.aun",
        ];

        // Helper closures for bit-banging I2C master on P1.0/P0.2 (SDA) and P0.1 (SCL)
        fn set_sda(sim: &mut Simulator, high: bool) {
            let d = if high { PinDrive::Floating } else { PinDrive::Low };
            sim.peripherals.gpio.set_external(1, 0, d);
            sim.peripherals.gpio.set_external(0, 2, d);
        }
        fn set_scl(sim: &mut Simulator, high: bool) {
            let d = if high { PinDrive::Floating } else { PinDrive::Low };
            sim.peripherals.gpio.set_external(0, 1, d);
        }
        fn step_us(sim: &mut Simulator, us: f64) {
            sim.run(RunConfig {
                duration_us: Some(us),
                stop_on_halt: false,
                ..Default::default()
            });
        }
        fn wait_scl_high(sim: &mut Simulator) {
            set_scl(sim, true);
            for _ in 0..200 {
                step_us(sim, 1.0);
                if sim.peripherals.gpio.resolve_pin(0, 1).to_bool() {
                    return;
                }
            }
            panic!("I2C slave clock-stretch timeout");
        }
        fn i2c_start(sim: &mut Simulator) {
            set_sda(sim, true);
            set_scl(sim, true);
            step_us(sim, 5.0);
            set_sda(sim, false);
            step_us(sim, 5.0);
            set_scl(sim, false);
            step_us(sim, 5.0);
        }
        fn i2c_stop(sim: &mut Simulator) {
            set_sda(sim, false);
            step_us(sim, 5.0);
            wait_scl_high(sim);
            step_us(sim, 5.0);
            set_sda(sim, true);
            step_us(sim, 10.0);
        }
        fn i2c_write_byte(sim: &mut Simulator, byte: u8) -> bool {
            for bit in (0..8).rev() {
                set_sda(sim, ((byte >> bit) & 1) != 0);
                step_us(sim, 5.0);
                wait_scl_high(sim);
                step_us(sim, 5.0);
                set_scl(sim, false);
                step_us(sim, 5.0);
            }
            // ACK bit
            set_sda(sim, true);
            step_us(sim, 5.0);
            wait_scl_high(sim);
            step_us(sim, 5.0);
            let ack = !sim.peripherals.gpio.resolve_pin(1, 0).to_bool();
            set_scl(sim, false);
            step_us(sim, 5.0);
            ack
        }
        fn i2c_read_byte(sim: &mut Simulator, master_ack: bool) -> u8 {
            set_sda(sim, true);
            let mut v = 0u8;
            for _ in 0..8 {
                step_us(sim, 5.0);
                wait_scl_high(sim);
                step_us(sim, 5.0);
                v = (v << 1) | u8::from(sim.peripherals.gpio.resolve_pin(1, 0).to_bool());
                set_scl(sim, false);
                step_us(sim, 5.0);
            }
            // Master ACK (Low) or NACK (High)
            set_sda(sim, !master_ack);
            step_us(sim, 5.0);
            wait_scl_high(sim);
            step_us(sim, 5.0);
            set_scl(sim, false);
            step_us(sim, 5.0);
            set_sda(sim, true);
            v
        }
        fn pulse_p1_4(sim: &mut Simulator) {
            sim.peripherals.gpio.set_external(1, 4, PinDrive::Low);
            step_us(sim, 10.0);
            sim.peripherals.gpio.set_external(1, 4, PinDrive::Floating);
            step_us(sim, 20.0);
        }

        for release in [false, true] {
            let out = compile_aun_with_inline(&files, "i2c_hooks_test", harness, release);
            let mut sim = Simulator::new();
            sim.load_intel_hex(&out.intel_hex, true).expect("load hex");
            set_sda(&mut sim, true);
            set_scl(&mut sim, true);
            sim.peripherals.gpio.set_external(1, 4, PinDrive::Floating);
            step_us(&mut sim, 2000.0);
            let tx = String::from_utf8_lossy(&sim.peripherals.uart0.tx_log).to_string();
            assert!(tx.contains("I2C_HOOKS:READY"), "missing banner: {tx}");

            // 1. Before any I2C access, user GPIO ISR MUST fire immediately (not blocked by exclusive_raw!)
            pulse_p1_4(&mut sim);
            assert_eq!(sim.peripherals.gpio.read_port_latch(2), 1, "release={release}: pre-I2C user IRQ");

            // 2. Unknown address 0x42 must NACK
            i2c_start(&mut sim);
            assert!(!i2c_write_byte(&mut sim, 0x42 << 1), "release={release}: unknown addr should NACK");
            i2c_stop(&mut sim);

            // 3. Write reg=0x03 to 0x58, then Repeated START and read 2 bytes (0x13, 0x14)
            i2c_start(&mut sim);
            assert!(i2c_write_byte(&mut sim, (0x58 << 1) | 0), "release={release}: 0x58 write ACK");
            assert!(i2c_write_byte(&mut sim, 0x03), "release={release}: reg=0x03 ACK");
            // Repeated START
            set_sda(&mut sim, true);
            step_us(&mut sim, 5.0);
            wait_scl_high(&mut sim);
            step_us(&mut sim, 5.0);
            set_sda(&mut sim, false);
            step_us(&mut sim, 5.0);
            set_scl(&mut sim, false);
            step_us(&mut sim, 5.0);
            assert!(i2c_write_byte(&mut sim, (0x58 << 1) | 1), "release={release}: 0x58 read ACK");
            let b0 = i2c_read_byte(&mut sim, true);
            let b1 = i2c_read_byte(&mut sim, false);
            i2c_stop(&mut sim);
            assert_eq!((b0, b1), (0x13, 0x14), "release={release}: 0x58 register auto-inc read");

            // 4. Second address 0x08 (FACES) returns 0xA5
            i2c_start(&mut sim);
            assert!(i2c_write_byte(&mut sim, (0x08 << 1) | 1), "release={release}: 0x08 read ACK");
            let faces = i2c_read_byte(&mut sim, false);
            i2c_stop(&mut sim);
            assert_eq!(faces, 0xA5, "release={release}: 0x08 FACES read");

            // 5. Immediately after I2C access (<100ms), user GPIO ISR must be suppressed
            pulse_p1_4(&mut sim);
            assert_eq!(sim.peripherals.gpio.read_port_latch(2), 1, "release={release}: user IRQ suppressed during exclusive window");

            // 6. After 120ms (>100ms exclusive window), user GPIO ISR must resume
            step_us(&mut sim, 120_000.0);
            pulse_p1_4(&mut sim);
            assert_eq!(sim.peripherals.gpio.read_port_latch(2), 2, "release={release}: user IRQ resumes after exclusive window");

            // 7. After wrapping Timer3 (1s later), user GPIO ISR must remain enabled (no wraparound lockup)
            step_us(&mut sim, 1_000_000.0);
            pulse_p1_4(&mut sim);
            assert_eq!(sim.peripherals.gpio.read_port_latch(2), 3, "release={release}: user IRQ stays active after 1s Timer3 wrap");
        }
    }

    #[test]
    fn phase1_delay_us_and_ms_accuracy_on_sim559() {
        let harness = r#"
use ch559::*;

pub fn main() {
    delay_ms(1u32);
}
"#;
        for release in [false, true] {
            let out = compile_aun_with_inline(
                &["src/ch559_target.aun", "src/io.aun", "src/ch559.aun"],
                "delay_bench",
                harness,
                release,
            );
            let (_sim, _tx, cycles) = run_hex_uart0(&out.intel_hex, 500_000);
            // At Fsys = 48 MHz, 1 ms = 48,000 cycles (exact count varies slightly
            // with CH559 Flash prefetch alignment, but must never under-wait or 2x drift).
            eprintln!("[delay_ms(1), release={release}] cycles={cycles} (target=48000)");
            assert!(
                (48_000..=56_000).contains(&cycles),
                "delay_ms(1) (release={release}) took {cycles} cycles, expected 48000..=56000"
            );
        }
    }
}
