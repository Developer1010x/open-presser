//! Top-level decompress() entry point, and the limits a caller sets.

use crate::{
    block::decompress_block,
    format::{crc32, read_header, BlockEntry, PpmoHeader},
    EngineError,
};

/// How much a caller lets one archive take.
///
/// An archive says how large it is, and that number is the sender's. These
/// limits are checked against the header before any block is decoded, so a
/// small input cannot make the decoder take a large amount of memory.
///
/// Decoding is safe without them too, in the sense that memory is taken only
/// for what was really decoded, never on a number in the header alone. But a
/// valid archive can still expand a great deal (text of one repeated byte
/// shrinks more than a hundred times), and while a block is decoded its list
/// of tokens can take several times the block's size. Only the caller knows
/// how much is too much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    /// The largest block, in bytes after decoding. One block is decoded in
    /// memory at a time, with a token list several times its size beside it.
    pub max_block_bytes: usize,
    /// The largest archive, in bytes after decoding.
    pub max_total_bytes: u64,
}

impl DecodeLimits {
    /// No limit beyond what the format itself can express. For input the
    /// caller made or trusts, such as a file of the user's own.
    pub const UNLIMITED: Self = Self {
        max_block_bytes: u32::MAX as usize,
        max_total_bytes: u64::MAX,
    };

    /// Whether an archive with this header and directory is within the
    /// limits.
    pub(crate) fn check(
        &self,
        header: &PpmoHeader,
        directory: &[BlockEntry],
    ) -> Result<(), EngineError> {
        // `read_header` has checked that no block is longer than the block
        // size and that the lengths add up to the original size, so the two
        // numbers below speak for every block.
        let largest_block = directory
            .iter()
            .map(|entry| entry.uncompressed_len)
            .max()
            .unwrap_or(0);
        if largest_block as u64 > self.max_block_bytes as u64
            || header.original_size > self.max_total_bytes
        {
            return Err(EngineError::LimitExceeded);
        }
        Ok(())
    }
}

/// 16 MiB a block and 1 GiB an archive: far above what the compressor makes
/// by default (64 KiB blocks), and an amount of memory a program can be
/// asked for without knowing who sent the input.
impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_block_bytes: 16 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
        }
    }
}

/// Decompress a PPMO-compressed buffer and return the original bytes, within
/// the default [`DecodeLimits`].
///
/// Any input gives `Ok` or `Err`: there is no input that makes this panic,
/// loop without end, or take memory beyond the limits.
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, EngineError> {
    decompress_with_limits(input, &DecodeLimits::default())
}

/// [`decompress`] with limits of the caller's choosing.
pub fn decompress_with_limits(input: &[u8], limits: &DecodeLimits) -> Result<Vec<u8>, EngineError> {
    let (header, directory, mut data_offset) = read_header(input)?;
    limits.check(&header, &directory)?;

    // Grown block by block as bytes are decoded. Taking `original_size` at
    // once would be taking the input's word for it.
    let mut out = Vec::new();

    for entry in &directory {
        // `read_header` has checked that the blocks fill the input exactly.
        let end = data_offset + entry.compressed_len as usize;
        let raw = decompress_block(&input[data_offset..end], entry.uncompressed_len as usize)?;

        if crc32(&raw) != entry.crc32 {
            return Err(EngineError::ChecksumMismatch);
        }

        // Room for this block, asked for in a way that can say no: an
        // archive larger than this machine can hold is an error.
        out.try_reserve(raw.len())
            .map_err(|_| EngineError::LimitExceeded)?;
        out.extend_from_slice(&raw);
        data_offset = end;
    }

    Ok(out)
}
