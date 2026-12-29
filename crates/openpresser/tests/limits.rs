//! The limits a caller sets, and archives of every small shape.

use openpresser::{
    compress, decompress, decompress_with_limits, verify, verify_with_limits, CompressOptions,
    DecodeLimits, EngineError,
};

fn options(block_size: usize) -> CompressOptions {
    CompressOptions {
        parallel: false,
        block_size,
        ..Default::default()
    }
}

#[test]
fn an_archive_over_the_total_limit_is_refused_before_any_block_is_decoded() {
    let plain = vec![7u8; 100_000];
    let archive = compress(&plain, &options(65536)).unwrap();
    let limits = DecodeLimits {
        max_block_bytes: 65536,
        max_total_bytes: 99_999,
        max_blocks: u32::MAX,
    };
    assert!(matches!(
        decompress_with_limits(&archive, &limits),
        Err(EngineError::LimitExceeded)
    ));
    assert!(matches!(
        verify_with_limits(&archive, &limits),
        Err(EngineError::LimitExceeded)
    ));

    // One byte more room, and it is let through.
    let limits = DecodeLimits {
        max_total_bytes: 100_000,
        ..limits
    };
    assert_eq!(decompress_with_limits(&archive, &limits).unwrap(), plain);
    assert!(verify_with_limits(&archive, &limits).is_ok());
}

#[test]
fn a_block_over_the_block_limit_is_refused() {
    let plain = vec![7u8; 10_000];
    let archive = compress(&plain, &options(8192)).unwrap();
    let limits = DecodeLimits {
        max_block_bytes: 8191,
        max_total_bytes: u64::MAX,
        max_blocks: u32::MAX,
    };
    assert!(matches!(
        decompress_with_limits(&archive, &limits),
        Err(EngineError::LimitExceeded)
    ));
    let limits = DecodeLimits {
        max_block_bytes: 8192,
        ..limits
    };
    assert_eq!(decompress_with_limits(&archive, &limits).unwrap(), plain);
}

/// The plain calls use the default limits. The archive here is a header
/// only: one block of one byte more than 16 MiB, and no real block behind
/// it. The limit is checked before any block is looked at, so the answer is
/// "too large", and nothing of that size is ever made.
#[test]
fn the_plain_calls_use_the_default_limits() {
    use openpresser::format::{write_header, BlockEntry, PpmoHeader};

    let big_block = DecodeLimits::default().max_block_bytes as u32 + 1;
    let header = PpmoHeader {
        flags: 0,
        block_count: 1,
        original_size: big_block as u64,
        block_size: big_block,
    };
    let entry = BlockEntry {
        compressed_len: 4,
        uncompressed_len: big_block,
        crc32: 0,
    };
    let mut archive = write_header(&header, &[entry]);
    archive.extend_from_slice(&[0, 0, 0, 0]);

    assert!(matches!(
        decompress(&archive),
        Err(EngineError::LimitExceeded)
    ));
    assert!(matches!(verify(&archive), Err(EngineError::LimitExceeded)));
    // With the limit out of the way the block is looked at, and refused for
    // what it is: four bytes are not a block.
    assert!(matches!(
        decompress_with_limits(&archive, &DecodeLimits::UNLIMITED),
        Err(EngineError::Truncated)
    ));
}

/// The checks added for hostile input must not refuse anything the
/// compressor makes. Many small inputs, of four kinds, with block sizes from
/// one byte up, so that blocks of every small length and a last block of
/// every remainder occur.
///
/// Kept small on purpose: every block costs a 32,768-entry table on each
/// side today, so thousands of one-byte blocks are slow to make and to read.
#[test]
fn what_the_compressor_makes_is_accepted_in_every_small_shape() {
    let text = b"the cat and the dog and the cat and the bird. ";
    let lengths: Vec<usize> = (0..=20).chain([31, 32, 33, 63, 64, 65, 129]).collect();
    for block_size in [1usize, 2, 3, 5, 16, 64, 65536] {
        for &len in &lengths {
            let kinds: [Vec<u8>; 4] = [
                vec![0u8; len],
                (0..len).map(|i| i as u8).collect(),
                (0..len as u64)
                    .map(|i| {
                        (i.wrapping_mul(6364136223846793005).wrapping_add(len as u64) >> 56) as u8
                    })
                    .collect(),
                text.iter().copied().cycle().take(len).collect(),
            ];
            for (kind, plain) in kinds.iter().enumerate() {
                // All four kinds for the shortest inputs, one in turn after.
                if len > 8 && kind != len % 4 {
                    continue;
                }
                let archive = compress(plain, &options(block_size)).unwrap();
                let back = decompress(&archive);
                assert!(
                    matches!(&back, Ok(out) if out == plain),
                    "length {len}, block size {block_size}, kind {kind}: {:?}",
                    back.as_ref().err()
                );
            }
        }
    }
}

/// `compress` never writes an archive the decoder would refuse: a block size
/// the header cannot hold is turned away before anything is made.
#[test]
fn a_block_size_the_format_cannot_hold_is_refused_by_compress() {
    assert!(matches!(
        compress(b"abc", &options(0)),
        Err(EngineError::InvalidOptions)
    ));
    assert!(matches!(
        compress(b"", &options(0)),
        Err(EngineError::InvalidOptions)
    ));

    // The largest size that fits is taken, and what it makes is read back.
    let archive = compress(b"abc", &options(u32::MAX as usize)).unwrap();
    assert_eq!(decompress(&archive).unwrap(), b"abc");

    // One more does not fit in 32 bits. (No such number on a 32-bit machine.)
    #[cfg(target_pointer_width = "64")]
    for too_big in [1usize << 32, (1usize << 32) + 65536, usize::MAX] {
        assert!(matches!(
            compress(b"abc", &options(too_big)),
            Err(EngineError::InvalidOptions)
        ));
    }
}
