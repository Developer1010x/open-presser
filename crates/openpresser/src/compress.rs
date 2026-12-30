//! Top-level [`compress`] entry point.
//!
//! Validates [`CompressOptions`], splits the input into blocks, delegates to
//! `block::compress_blocks` and writes the
//! archive header and payloads.

use crate::{
    block::{compress_blocks, split_into_blocks},
    format::{write_header, PpmoHeader, FLAG_PARALLEL, VERSION, VERSION_1},
    EngineError,
};

/// Options controlling compression behaviour.
///
/// Start from [`CompressOptions::default`] and change what is needed. More
/// options may be added, so a struct literal does not work outside this
/// crate.
///
/// ```
/// use openpresser::CompressOptions;
///
/// let options = CompressOptions::default().with_block_size(256 * 1024);
/// assert_eq!(options.block_size, 256 * 1024);
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct CompressOptions {
    /// Block size in bytes (default 65536).
    pub block_size: usize,
    /// Hash chain search depth (default 32). A depth of 0 or 1 finds no
    /// matches because the first chain entry examined is the current
    /// position itself.
    pub max_depth: usize,
    /// Whether to compress blocks on several threads (default true). Needs
    /// the `parallel` feature; without it this is ignored.
    pub parallel: bool,
}

impl Default for CompressOptions {
    fn default() -> Self {
        CompressOptions {
            block_size: 65536,
            max_depth: 32,
            parallel: true,
        }
    }
}

impl CompressOptions {
    /// These options with another [`block_size`](Self::block_size).
    #[must_use]
    pub const fn with_block_size(mut self, block_size: usize) -> Self {
        self.block_size = block_size;
        self
    }

    /// These options with another [`max_depth`](Self::max_depth).
    #[must_use]
    pub const fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// These options with [`parallel`](Self::parallel) on or off.
    #[must_use]
    pub const fn with_parallel(mut self, parallel: bool) -> Self {
        self.parallel = parallel;
        self
    }
}

/// Compress `input` with PPMO and return the compressed bytes.
///
/// The block size must be between 1 byte and `u32::MAX` bytes: the header
/// holds it, and every block length, in 32 bits. Anything else is
/// [`EngineError::InvalidOptions`], and so is an input that would need more
/// blocks than 32 bits can count. An archive is never written that the
/// format cannot hold.
///
/// That is not the same as "every reader takes it": a reader has limits of
/// its own ([`DecodeLimits`](crate::DecodeLimits)). With a block size of a
/// few bytes, an input of some megabytes becomes more than 2^20 blocks,
/// which [`decompress`](crate::decompress) refuses by default;
/// [`DecodeLimits::with_max_blocks`](crate::DecodeLimits::with_max_blocks)
/// lifts that.
pub fn compress(input: &[u8], opts: &CompressOptions) -> Result<Vec<u8>, EngineError> {
    compress_as(input, opts, VERSION)
}

/// As [`compress`], but writes format version 1: the form that releases
/// before version 2 of the format read. The archive is larger and slower
/// to make and to read. Use it only for a reader that cannot be changed.
///
/// # Errors
///
/// As [`compress`].
pub fn compress_v1(input: &[u8], opts: &CompressOptions) -> Result<Vec<u8>, EngineError> {
    compress_as(input, opts, VERSION_1)
}

fn compress_as(input: &[u8], opts: &CompressOptions, version: u8) -> Result<Vec<u8>, EngineError> {
    if opts.block_size == 0 || opts.block_size as u64 > u64::from(u32::MAX) {
        return Err(EngineError::InvalidOptions);
    }
    if input.len().div_ceil(opts.block_size) as u64 > u64::from(u32::MAX) {
        return Err(EngineError::InvalidOptions);
    }
    let blocks = split_into_blocks(input, opts.block_size);
    let (compressed, entries) = compress_blocks(&blocks, opts, version);
    // A block of data that does not compress comes out a little longer than
    // it went in, so one close to 4 GiB could pass what 32 bits hold.
    if compressed
        .iter()
        .any(|block| block.len() as u64 > u64::from(u32::MAX))
    {
        return Err(EngineError::InvalidOptions);
    }

    let flags = if opts.parallel { FLAG_PARALLEL } else { 0 };
    let header = PpmoHeader {
        version,
        flags,
        block_count: entries.len() as u32,
        original_size: input.len() as u64,
        block_size: opts.block_size as u32,
    };

    let header_bytes = write_header(&header, &entries);

    let total: usize = compressed.iter().map(|b| b.len()).sum();
    let mut out = Vec::with_capacity(header_bytes.len() + total);
    out.extend_from_slice(&header_bytes);
    for block in &compressed {
        out.extend_from_slice(block);
    }

    Ok(out)
}
