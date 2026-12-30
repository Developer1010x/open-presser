//! Block splitting and parallel compression, and the one-call forms of
//! coding a block of format version 1.
//!
//! Per-block wire format of version 1 (version 2 is described in
//! `docs/FORMAT.md` and written by `Encoder`):
//! ```text
//!   [u32 LE pivot]
//!   [u32 LE left_token_count]
//!   [u16 LE Huffman table entry count]
//!   [(symbol u16 LE, len u8) × count]   — Huffman table
//!   [bitstream]                          — combined (left ++ right) Huffman-coded tokens
//! ```

use crate::{
    codec::{Decoder, Encoder},
    compress::CompressOptions,
    format::{crc32, BlockEntry},
    EngineError,
};

/// Compress a single raw block into the PPMO per-block wire format.
///
/// For many blocks, use one [`Encoder`] for all of them: this function
/// makes a new one, with all its working memory, at every call.
///
/// ```
/// use openpresser::block::{compress_block, decompress_block};
/// use openpresser::CompressOptions;
///
/// let plain = b"abracadabra abracadabra";
/// let coded = compress_block(plain, &CompressOptions::default());
/// let back = decompress_block(&coded, plain.len()).unwrap();
/// assert_eq!(back, plain);
/// ```
pub fn compress_block(block: &[u8], opts: &CompressOptions) -> Vec<u8> {
    let mut out = Vec::new();
    Encoder::new(opts.max_depth).pack_block_v1(block, &mut out);
    out
}

/// Decompress a single compressed block back to raw bytes: exactly
/// `uncompressed_len` of them, or an error.
///
/// `uncompressed_len` is the caller's: it bounds the memory this call takes
/// and the work it does. Give it the length the block is known to have (the
/// block directory of an archive, checked against the caller's limits), not
/// a number taken from the block itself.
///
/// For many blocks, use one [`Decoder`] for all of them.
pub fn decompress_block(
    compressed: &[u8],
    uncompressed_len: usize,
) -> Result<Vec<u8>, EngineError> {
    let mut out = Vec::new();
    Decoder::new().decompress_block_v1(compressed, uncompressed_len, &mut out)?;
    Ok(out)
}

/// Split `data` into blocks of at most `block_size` bytes.
///
/// # Panics
///
/// Panics if `block_size == 0` and `data` is non-empty, via `slice::chunks`.
pub(crate) fn split_into_blocks(data: &[u8], block_size: usize) -> Vec<&[u8]> {
    data.chunks(block_size).collect()
}

/// One encoder for all the blocks, on this thread.
fn compress_in_turn(blocks: &[&[u8]], opts: &CompressOptions, version: u8) -> Vec<Vec<u8>> {
    let mut encoder = Encoder::new(opts.max_depth);
    blocks
        .iter()
        .map(|block| {
            let mut out = Vec::new();
            encoder.archive_block(version, block, &mut out);
            // The buffer was given room for the worst case.
            out.shrink_to_fit();
            out
        })
        .collect()
}

#[cfg(feature = "parallel")]
fn compress_each(blocks: &[&[u8]], opts: &CompressOptions, version: u8) -> Vec<Vec<u8>> {
    if opts.parallel && blocks.len() > 1 {
        use rayon::prelude::*;
        // One encoder for each piece of work the thread pool cuts the list
        // into, used for every block of that piece.
        blocks
            .par_iter()
            .map_init(
                || Encoder::new(opts.max_depth),
                |encoder, block| {
                    let mut out = Vec::new();
                    encoder.archive_block(version, block, &mut out);
                    out.shrink_to_fit();
                    out
                },
            )
            .collect()
    } else {
        compress_in_turn(blocks, opts, version)
    }
}

/// Without the `parallel` feature every block is compressed on this thread,
/// whatever the options ask for. The bytes produced are the same.
#[cfg(not(feature = "parallel"))]
fn compress_each(blocks: &[&[u8]], opts: &CompressOptions, version: u8) -> Vec<Vec<u8>> {
    compress_in_turn(blocks, opts, version)
}

/// Compress all blocks, optionally in parallel.
/// Returns `(compressed_blocks, block_entries)`.
pub(crate) fn compress_blocks(
    blocks: &[&[u8]],
    opts: &CompressOptions,
    version: u8,
) -> (Vec<Vec<u8>>, Vec<BlockEntry>) {
    let compressed = compress_each(blocks, opts, version);

    let entries: Vec<BlockEntry> = compressed
        .iter()
        .zip(blocks.iter())
        .map(|(c, &b)| BlockEntry {
            compressed_len: c.len() as u32,
            uncompressed_len: b.len() as u32,
            crc32: crc32(b),
        })
        .collect();

    (compressed, entries)
}
