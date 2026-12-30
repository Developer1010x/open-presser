//! Round trips over inputs and options that nobody wrote down.
//!
//! `proptest` makes them up: a block size from 1 byte to 256 KiB, a search
//! depth from 0 to 64, and an input that is empty, one byte, all one value,
//! random, or text. Whatever the compressor makes of them must be accepted
//! by the decoder and come back byte for byte. When a case fails, proptest
//! shrinks it to the smallest input that still fails and saves it beside
//! this file, so it is tried first on every later run.

use openpresser::{
    compress, decompress_with_limits, inspect, verify_with_limits, BlockKind, CompressOptions,
    DecodeLimits, Decoder, Encoder,
};
use proptest::prelude::*;

const TEXT: &[u8] = b"It was the best of times, it was the worst of times, it was the age of \
wisdom, it was the age of foolishness, it was the epoch of belief, it was the epoch of \
incredulity. ";

/// A block size, with the small ones as likely as the large: the edges are
/// at one byte, at a few bytes, and at the 64 KiB default.
fn block_size() -> impl Strategy<Value = usize> {
    prop_oneof![
        1usize..=8,
        9usize..=300,
        301usize..=8192,
        Just(65536usize),
        8193usize..=262_144,
    ]
}

/// An input of one of the five kinds the card names, at most `max` bytes.
fn input(max: usize) -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(Vec::new()),
        any::<u8>().prop_map(|byte| vec![byte]),
        (any::<u8>(), 0..=max).prop_map(|(byte, len)| vec![byte; len]),
        proptest::collection::vec(any::<u8>(), 0..=max),
        (0..TEXT.len(), 0..=max).prop_map(|(from, len)| TEXT
            .iter()
            .copied()
            .cycle()
            .skip(from)
            .take(len)
            .collect()),
    ]
}

/// A block size and depth, and an input cut into at most twelve blocks.
/// Every block has tables of its own to make, so thousands of tiny blocks
/// would make one case slow in a build without optimisation.
fn case() -> impl Strategy<Value = (usize, usize, Vec<u8>)> {
    (block_size(), 0usize..=64).prop_flat_map(|(block_size, depth)| {
        let max = (block_size * 12).min(300_000);
        (Just(block_size), Just(depth), input(max))
    })
}

proptest! {
    // Few cases, because the large ones are slow without optimisation. Set
    // PROPTEST_CASES for a longer run.
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn what_goes_in_comes_out((block_size, max_depth, plain) in case()) {
        let options = CompressOptions::default().with_block_size(block_size).with_max_depth(max_depth).with_parallel(false);
        let archive = compress(&plain, &options).unwrap();

        let info = inspect(&archive).unwrap();
        prop_assert_eq!(info.original_size, plain.len() as u64);
        prop_assert_eq!(info.block_size as usize, block_size);
        prop_assert_eq!(info.block_count as usize, plain.len().div_ceil(block_size));

        // Limits that fit this input exactly: nothing the compressor makes
        // is larger than it says.
        let limits = DecodeLimits::new(block_size, plain.len() as u64);
        let restored = decompress_with_limits(&archive, &limits).unwrap();
        prop_assert!(restored == plain, "the restored bytes differ");
        verify_with_limits(&archive, &limits).unwrap();
    }

    /// Blocks of any kinds and lengths, one after another through one
    /// encoder and one decoder that are kept: each comes back as it went
    /// in, in both forms, and is coded as an encoder that has coded nothing
    /// before would code it. Nothing of one block is left for the next.
    #[test]
    fn kept_coders_give_each_block_what_new_ones_would(
        max_depth in 0usize..=64,
        blocks in proptest::collection::vec(input(6000), 1..8),
    ) {
        let mut encoder = Encoder::new(max_depth);
        let mut decoder = Decoder::new();
        let (mut coded, mut fresh, mut back) = (Vec::new(), Vec::new(), vec![7u8; 3]);
        for block in &blocks {
            encoder.pack_block(block, &mut coded);
            Encoder::new(max_depth).pack_block(block, &mut fresh);
            prop_assert!(coded == fresh, "a kept encoder codes a block otherwise");
            decoder
                .decompress_block(BlockKind::Packed, &coded, block.len(), &mut back)
                .unwrap();
            prop_assert!(back == *block, "the packed block came back changed");

            let kind = encoder.compress_block(block, &mut coded);
            prop_assert!(coded.len() <= block.len());
            decoder
                .decompress_block(kind, &coded, block.len(), &mut back)
                .unwrap();
            prop_assert!(back == *block, "the block came back changed");

            // The wrong length is refused, and leaves the decoder usable.
            prop_assert!(decoder
                .decompress_block(kind, &coded, block.len() + 1, &mut back)
                .is_err());
        }
    }

    /// One more byte of room in the limits than is needed is allowed, one
    /// less is refused: the limits bind exactly at the size of the input.
    #[test]
    fn the_limits_bind_at_the_size_of_the_input(
        (block_size, max_depth, plain) in case().prop_filter("not empty", |(_, _, p)| !p.is_empty())
    ) {
        let options = CompressOptions::default().with_block_size(block_size).with_max_depth(max_depth).with_parallel(false);
        let archive = compress(&plain, &options).unwrap();

        let too_small = DecodeLimits::new(block_size, plain.len() as u64 - 1);
        prop_assert!(matches!(
            decompress_with_limits(&archive, &too_small),
            Err(openpresser::EngineError::LimitExceeded)
        ));

        let largest_block = plain.len().min(block_size);
        let block_too_small = DecodeLimits::new(largest_block - 1, u64::MAX);
        prop_assert!(matches!(
            decompress_with_limits(&archive, &block_too_small),
            Err(openpresser::EngineError::LimitExceeded)
        ));
    }
}
