//! Compress what the fuzzer gives, restore it, compare.
//!
//! The first two bytes of the input choose the block size and the search
//! depth; the rest is the data. Everything the compressor makes must be
//! accepted by the decoder and come back byte for byte.

#![no_main]

use libfuzzer_sys::fuzz_target;
use openpresser::{
    compress, decompress_with_limits, inspect, verify, CompressOptions, DecodeLimits,
};

const BLOCK_SIZES: [usize; 8] = [1, 2, 3, 7, 64, 1000, 4096, 65536];

fuzz_target!(|data: &[u8]| {
    let Some((choice, plain)) = data.split_first_chunk::<2>() else {
        return;
    };
    let block_size = BLOCK_SIZES[choice[0] as usize % BLOCK_SIZES.len()];
    let max_depth = choice[1] as usize % 65;
    // Every block costs a table of 32,768 entries on each side today, so an
    // input cut into many blocks makes a run crawl. Eight blocks are enough
    // to have a first, a middle and a short last one.
    let plain = &plain[..plain.len().min(block_size * 8)];

    let options = CompressOptions {
        block_size,
        max_depth,
        parallel: false,
    };
    let archive = compress(plain, &options).expect("these options are valid");

    let info = inspect(&archive).expect("our own archive has a readable header");
    assert_eq!(info.original_size, plain.len() as u64);
    assert_eq!(info.block_size as usize, block_size);

    let restored = decompress_with_limits(&archive, &DecodeLimits::UNLIMITED)
        .expect("our own archive decodes");
    assert!(restored == plain, "the restored bytes differ");
    // Within the default limits too, which these sizes are far below.
    verify(&archive).expect("our own archive verifies");
});
