//! One block, with the length it is expected to have chosen by the fuzzer.
//!
//! No checksum stands in front of a block, so every byte reaches the
//! decoder. The first three bytes of the input are the expected length (up
//! to 1 MiB); the rest is the block.

#![no_main]

use libfuzzer_sys::fuzz_target;
use openpresser::block::decompress_block;

fuzz_target!(|data: &[u8]| {
    let Some((length, block)) = data.split_first_chunk::<3>() else {
        return;
    };
    let expected = u32::from_le_bytes([length[0], length[1], length[2], 0]) as usize & 0xF_FFFF;

    if let Ok(bytes) = decompress_block(block, expected) {
        // Never more and never fewer bytes than the caller asked for.
        assert_eq!(bytes.len(), expected);
    }
});
