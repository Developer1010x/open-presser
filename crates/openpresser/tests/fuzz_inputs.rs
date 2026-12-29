//! Every saved fuzz input, replayed with the stable compiler.
//!
//! `fuzz/seeds/<target>/` holds the inputs a fuzz run starts from, and
//! `fuzz/regressions/<target>/` every input that once made a target fail.
//! This test runs each of them through the code the fuzzer runs
//! (`fuzz/checks.rs`), so they are checked on every platform by `cargo
//! test`, without the fuzzer.

use std::path::Path;

#[path = "../fuzz/checks.rs"]
mod checks;

type Check = fn(&[u8]);

const TARGETS: [(&str, Check); 5] = [
    ("decompress", checks::decompress),
    ("decompress_block", checks::decompress_block),
    ("deserialise_table", checks::deserialise_table),
    ("roundtrip", checks::roundtrip),
    ("structured", checks::structured),
];

/// Runs every file of `fuzz/<kind>/<target>/` and says how many there were.
fn replay(kind: &str, target: &str, check: Check) -> usize {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fuzz")
        .join(kind)
        .join(target);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries {
        let path = entry.expect("a readable folder").path();
        if !path.is_file() {
            continue;
        }
        let input = std::fs::read(&path).expect("a readable input");
        // A failure names the file in the panic message of the thread.
        eprintln!(
            "{kind}/{target}/{}",
            path.file_name().unwrap().to_string_lossy()
        );
        check(&input);
        count += 1;
    }
    count
}

#[test]
fn every_seed_passes() {
    for (target, check) in TARGETS {
        let count = replay("seeds", target, check);
        // The seeds are part of the repository: a target with none means
        // they were lost, and the fuzzer would start from nothing.
        assert!(count > 0, "no seeds for {target}");
    }
}

#[test]
fn every_input_that_once_failed_passes() {
    for (target, check) in TARGETS {
        replay("regressions", target, check);
    }
}
