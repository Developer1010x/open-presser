//! Top-level decompress() entry point, and the limits a caller sets.

use crate::{
    codec::Decoder,
    format::{crc32, parse_base, read_header, PpmoHeader, HEADER_BASE_LEN},
    EngineError,
};

/// How much a caller lets one archive take.
///
/// An archive says how large it is, and that number is the sender's. These
/// limits are checked against the header before any block is decoded, so a
/// small input cannot make the decoder take a large amount of memory.
///
/// Decoding is safe without them too, in the sense that memory is never
/// taken on a number in the header alone: what a block is given is bounded
/// by the bytes of it that are really there (at most 1,032 bytes of room
/// for each). But a valid archive can still expand that much, and a block
/// of format version 1 is decoded through a list of tokens that can take
/// several times the block's size. Only the caller knows how much is too
/// much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct DecodeLimits {
    /// The largest block, in bytes after decoding. One block is decoded in
    /// memory at a time, with a token list several times its size beside it.
    pub max_block_bytes: usize,
    /// The largest archive, in bytes after decoding.
    pub max_total_bytes: u64,
    /// The most blocks in one archive. The directory of an archive is held
    /// in memory while it is read, 12 bytes for a block, and an archive of
    /// very small blocks has a very long one: this is what bounds it.
    pub max_blocks: u32,
}

impl DecodeLimits {
    /// Build limits from the two bounds. Needed because the type is
    /// `#[non_exhaustive]`: a caller outside the crate cannot construct it
    /// with a struct literal, but can call this `const fn` in a `const`
    /// item.
    ///
    /// The number of blocks is bounded too, at [`Self::DEFAULT_MAX_BLOCKS`]
    /// (2^20), whatever the two bounds given here are: an archive with more
    /// blocks than that is refused with [`EngineError::LimitExceeded`], even
    /// by `new(usize::MAX, u64::MAX)`. It is reached only with blocks far
    /// smaller than the usual 64 KiB (2^20 blocks of that size are 64 GiB).
    /// [`with_max_blocks`](Self::with_max_blocks) sets another bound, and
    /// [`UNLIMITED`](Self::UNLIMITED) has none.
    pub const fn new(max_block_bytes: usize, max_total_bytes: u64) -> Self {
        Self {
            max_block_bytes,
            max_total_bytes,
            max_blocks: Self::DEFAULT_MAX_BLOCKS,
        }
    }

    /// The most blocks an archive may have unless the caller says
    /// otherwise: 2^20, which is 12 MiB of directory, and 64 GiB of data at
    /// the block size the compressor uses by default.
    pub const DEFAULT_MAX_BLOCKS: u32 = 1 << 20;

    /// These limits with another bound on the number of blocks.
    pub const fn with_max_blocks(mut self, max_blocks: u32) -> Self {
        self.max_blocks = max_blocks;
        self
    }

    /// No limit beyond what the format itself can express. For input the
    /// caller made or trusts, such as a file of the user's own.
    pub const UNLIMITED: Self = Self::new(u32::MAX as usize, u64::MAX).with_max_blocks(u32::MAX);

    /// Whether an archive with this header is within the limits. The header
    /// alone says it, so this is asked before the directory is read.
    pub(crate) fn check(&self, header: &PpmoHeader) -> Result<(), EngineError> {
        // Every block but the last is one block size long, and the lengths
        // add up to the original size: the largest block is the smaller of
        // the two. A directory that says otherwise is refused as it is read.
        let largest_block = u64::from(header.block_size).min(header.original_size);
        if largest_block > self.max_block_bytes as u64
            || header.original_size > self.max_total_bytes
            || header.block_count > self.max_blocks
        {
            return Err(EngineError::LimitExceeded);
        }
        Ok(())
    }
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_block_bytes: 16 * 1024 * 1024,
            max_total_bytes: 1024 * 1024 * 1024,
            max_blocks: Self::DEFAULT_MAX_BLOCKS,
        }
    }
}

/// Decompress a PPMO-compressed buffer and return the original bytes, within
/// the default [`DecodeLimits`].
///
/// Any input gives `Ok` or `Err`: there is no input that makes this panic,
/// loop without end, or decode more bytes than the limits allow.
///
/// `max_total_bytes` is a bound on the number of plain bytes produced, not
/// on peak memory: the output buffer grows one block at a time, and the
/// standard library may hand back more capacity than asked for (what
/// `try_reserve` does in practice). For a short-lived call that is the
/// buffer's size; a decoder reused many times may hold more capacity
/// between calls. Peak memory is within two times the decoded length plus
/// one block of working memory.
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, EngineError> {
    decompress_with_limits(input, &DecodeLimits::default())
}

/// [`decompress`] with limits of the caller's choosing.
///
/// ```
/// use openpresser::{compress, decompress_with_limits, DecodeLimits, EngineError};
///
/// let archive = compress(b"hello", &Default::default()).unwrap();
///
/// // A caller that refuses anything over 1 KiB.
/// let tight = DecodeLimits::new(1024, 1024);
/// let got = decompress_with_limits(&archive, &tight).unwrap();
/// assert_eq!(got, b"hello");
///
/// // The same archive given tighter limits is refused rather than decoded.
/// let strict = DecodeLimits::new(1, 1);
/// assert!(matches!(
///     decompress_with_limits(&archive, &strict),
///     Err(EngineError::LimitExceeded),
/// ));
/// ```
pub fn decompress_with_limits(input: &[u8], limits: &DecodeLimits) -> Result<Vec<u8>, EngineError> {
    // Grown block by block as bytes are decoded. Taking `original_size` at
    // once would be taking the input's word for it.
    let mut out = Vec::new();
    for_each_block(input, limits, |raw| {
        // Room for this block, asked for in a way that can say no: an
        // archive larger than this machine can hold is an error.
        out.try_reserve(raw.len())
            .map_err(|_| EngineError::LimitExceeded)?;
        out.extend_from_slice(raw);
        Ok(())
    })?;
    Ok(out)
}

/// Walk the blocks of `input` after the header, decode each one, check its
/// CRC32, and call `on_block` with the decoded bytes. The bytes are dropped
/// as soon as `on_block` returns, so peak memory is one block plus whatever
/// the callback keeps.
pub(crate) fn for_each_block(
    input: &[u8],
    limits: &DecodeLimits,
    mut on_block: impl FnMut(&[u8]) -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    // The limits are asked first, of the first 26 bytes alone: the
    // directory is neither read nor given memory for an archive they refuse.
    let Some(base) = input.first_chunk::<HEADER_BASE_LEN>() else {
        return Err(EngineError::Truncated);
    };
    limits.check(&parse_base(base)?)?;
    let (header, directory, mut data_offset) = read_header(input)?;

    let mut decoder = Decoder::new();
    let mut raw = Vec::new();
    for entry in &directory {
        // `read_header` has checked that the blocks fill the input exactly.
        let end = data_offset + entry.compressed_len as usize;
        decoder.archive_block(
            header.version,
            &input[data_offset..end],
            entry.uncompressed_len as usize,
            &mut raw,
        )?;
        if crc32(&raw) != entry.crc32 {
            return Err(EngineError::ChecksumMismatch);
        }
        on_block(&raw)?;
        data_offset = end;
    }
    Ok(())
}
