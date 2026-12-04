#[cfg(test)]
mod tests {
    use aun_mcs51::{CompileOptions, Mcs51Output, compile_mcs51};
    use sim559::loader::parse_intel_hex;
    use sim559::peripherals::gpio::LogicLevel;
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
        // address in the same CPU step, so setting a breakpoint at the LJMP
        // target catches ISR entry reliably for both Aun and SDCC binaries.
        if sim.memory.read_code(vector_addr) == 0x02 {
            let hi = sim.memory.read_code(vector_addr + 1) as u16;
            let lo = sim.memory.read_code(vector_addr + 2) as u16;
            (hi << 8) | lo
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
}
