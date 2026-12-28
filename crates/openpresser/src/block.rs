//! Block splitting and parallel compression.
//!
//! Per-block wire format:
//!   [u32 LE pivot]
//!   [u32 LE left_token_count]
//!   [u16 LE Huffman table entry count]
//!   [(symbol u16 LE, len u8) × count]   — Huffman table
//!   [bitstream]                          — combined (left ++ right) Huffman-coded tokens

use crate::{
    compress::CompressOptions,
    format::{crc32, BlockEntry},
    huffman::{decode_tokens, deserialise_table, encode_tokens, serialise_table},
    middle_out::{decode_bidirectional, encode_bidirectional},
    EngineError,
};

/// Compress a single raw block into the PPMO per-block wire format.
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
    let (pivot, left_tokens, right_tokens) = encode_bidirectional(block, opts.max_depth);
    let left_count = left_tokens.len() as u32;

    // Combine: left tokens first, then right tokens
    let mut combined = left_tokens;
    combined.extend(right_tokens);

    let (table, bitstream) = encode_tokens(&combined);
    let table_bytes = serialise_table(&table);

    let mut out = Vec::with_capacity(8 + table_bytes.len() + bitstream.len());
    out.extend_from_slice(&(pivot as u32).to_le_bytes()); // 4 bytes
    out.extend_from_slice(&left_count.to_le_bytes()); // 4 bytes
    out.extend_from_slice(&table_bytes); // 2 + count*3 bytes
    out.extend_from_slice(&bitstream);
    out
}

/// Decompress a single compressed block back to raw bytes: exactly
/// `uncompressed_len` of them, or an error.
///
/// `uncompressed_len` is the caller's: it bounds the memory this call takes
/// and the work it does. Give it the length the block is known to have (the
/// block directory of an archive, checked against the caller's limits), not
/// a number taken from the block itself.
pub fn decompress_block(
    compressed: &[u8],
    uncompressed_len: usize,
) -> Result<Vec<u8>, EngineError> {
    let Some(head) = compressed.get(..8) else {
        return Err(EngineError::Truncated);
    };
    let pivot = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let left_count = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
    if pivot > uncompressed_len {
        return Err(EngineError::LengthMismatch);
    }

    let (table, table_consumed) = deserialise_table(&compressed[8..])?;
    // `deserialise_table` read that many bytes, so they are there.
    let bitstream = &compressed[8 + table_consumed..];

    let combined = decode_tokens(&table, bitstream, uncompressed_len)?;

    if left_count > combined.len() {
        return Err(EngineError::LengthMismatch);
    }
    let (left_tokens, right_tokens) = combined.split_at(left_count);

    decode_bidirectional(pivot, left_tokens, right_tokens, uncompressed_len)
}

/// Split `data` into blocks of at most `block_size` bytes.
///
/// # Panics
///
/// Panics if `block_size == 0` and `data` is non-empty, via `slice::chunks`.
pub(crate) fn split_into_blocks(data: &[u8], block_size: usize) -> Vec<&[u8]> {
    data.chunks(block_size).collect()
}

#[cfg(feature = "parallel")]
fn compress_each(blocks: &[&[u8]], opts: &CompressOptions) -> Vec<Vec<u8>> {
    if opts.parallel && blocks.len() > 1 {
        use rayon::prelude::*;
        blocks.par_iter().map(|b| compress_block(b, opts)).collect()
    } else {
        blocks.iter().map(|b| compress_block(b, opts)).collect()
    }
}

/// Without the `parallel` feature every block is compressed on this thread,
/// whatever the options ask for. The bytes produced are the same.
#[cfg(not(feature = "parallel"))]
fn compress_each(blocks: &[&[u8]], opts: &CompressOptions) -> Vec<Vec<u8>> {
    blocks.iter().map(|b| compress_block(b, opts)).collect()
}

/// Compress all blocks, optionally in parallel.
/// Returns `(compressed_blocks, block_entries)`.
pub(crate) fn compress_blocks(
    blocks: &[&[u8]],
    opts: &CompressOptions,
) -> (Vec<Vec<u8>>, Vec<BlockEntry>) {
    let compressed = compress_each(blocks, opts);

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
