//! Any bytes at all, given to the three calls that take a whole archive.
//!
//! The decoder must answer, and the three answers must agree with each
//! other.

#![no_main]

use libfuzzer_sys::fuzz_target;
use openpresser::{decompress_with_limits, inspect, verify_with_limits, DecodeLimits};

/// Small, so that a run spends its time on many inputs, not on a few big
/// ones. The fuzzer's own memory limit stands behind these.
const LIMITS: DecodeLimits = DecodeLimits {
    max_block_bytes: 1 << 20,
    max_total_bytes: 8 << 20,
};

fuzz_target!(|data: &[u8]| {
    let unpacked = decompress_with_limits(data, &LIMITS);
    let verified = verify_with_limits(data, &LIMITS);
    let inspected = inspect(data);

    // `verify` decodes the same blocks and checks the same sums.
    assert_eq!(unpacked.is_ok(), verified.is_ok());
    if let Ok(bytes) = &unpacked {
        // What decodes was a readable header, and is as long as it said.
        let info = inspected
            .as_ref()
            .expect("decodes, so the header is readable");
        assert_eq!(bytes.len() as u64, info.original_size);
        assert!(bytes.len() as u64 <= LIMITS.max_total_bytes);
    }
});
