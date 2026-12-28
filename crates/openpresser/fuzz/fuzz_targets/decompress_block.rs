//! Fuzz target. What it does with an input is `checks::decompress_block`, in
//! `fuzz/checks.rs`, which the ordinary test `tests/fuzz_inputs.rs` runs
//! too.

#![no_main]

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../checks.rs"]
mod checks;

fuzz_target!(|data: &[u8]| checks::decompress_block(data));
