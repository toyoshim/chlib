#[cfg(test)]
mod tests {
    use aun_mcs51::{CompileOptions, Mcs51Output, compile_mcs51};
    use sim559::sim::{RunConfig, Simulator};
    use std::path::{Path, PathBuf};

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn compile_aun_example(rel_files: &[&str], release: bool) -> Mcs51Output {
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
            let out = compile_aun_example(&files, release);
            let (_sim, tx, cycles) = run_hex_uart0(&out.intel_hex, 2_000_000);
            for line in expected_lines {
                assert!(
                    tx.contains(line),
                    "aes_example (release={release}) missing `{line}` in UART0 output:\n{tx}"
                );
            }
            if release {
                eprintln!(
                    "[Aun --release] aes_example: ROM={} B, Data={} B, XData={} B, Stack={} B, sim559 cycles={}",
                    out.resident_bin.len(),
                    out.data_bytes,
                    out.xdata_bytes,
                    out.idata_stack_bytes,
                    cycles
                );
            }
        }

        // Compare against SDCC baseline if built
        let sdcc_ihx = repo_root().join("example/build/aes_example.ihx");
        if let Ok(hex) = std::fs::read_to_string(&sdcc_ihx) {
            let (_sim, tx, cycles) = run_hex_uart0(&hex, 2_000_000);
            for line in expected_lines {
                assert!(
                    tx.contains(line),
                    "SDCC aes_example missing `{line}` in UART0 output:\n{tx}"
                );
            }
            eprintln!("[SDCC baseline] aes_example: sim559 cycles={cycles}");
        }
    }

    #[test]
    fn phase1_timer3_example_boots_and_enables_timer3() {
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
            let out = compile_aun_example(&files, release);
            let (mut sim, tx, _cycles) = run_hex_uart0(&out.intel_hex, 500_000);
            assert!(
                tx.contains("Timer3 Example"),
                "timer3_example (release={release}) missing banner in UART0:\n{tx}"
            );
            // P1.5 configured as output (P1_DIR bit 5 = 0x20)
            let p1_dir = sim.peripherals.read_sfr(0xBA, false, &sim.memory);
            assert_ne!(
                p1_dir & 0x20,
                0,
                "expected P1_DIR.5 set for LED output (P1_DIR=0x{p1_dir:02X})"
            );
            if release {
                eprintln!(
                    "[Aun --release] timer3_example: ROM={} B, Data={} B, XData={} B, Stack={} B",
                    out.resident_bin.len(),
                    out.data_bytes,
                    out.xdata_bytes,
                    out.idata_stack_bytes
                );
            }
        }
    }
}
