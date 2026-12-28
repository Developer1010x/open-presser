//! Inspection and integrity verification for PPMO archives.
//!
//! These helpers let callers examine a compressed buffer's metadata and check
//! its integrity **without** keeping the fully decompressed output around — the
//! header, the block directory and every per-block CRC32 are validated in a
//! single streaming pass.
//!
//! ```
//! use openpresser::{compress, inspect, verify, CompressOptions};
//!
//! let compressed = compress(b"hello openpresser", &CompressOptions::default()).unwrap();
//!
//! let meta = inspect(&compressed).unwrap();
//! assert_eq!(meta.original_size, 17);
//!
//! assert!(verify(&compressed).is_ok());
//! ```

use crate::{
    block::decompress_block,
    decompress::DecodeLimits,
    format::{crc32, read_header},
    EngineError,
};

/// High-level metadata describing a PPMO archive, derived purely from its
/// header and block directory (no block payloads are decoded).
#[derive(Debug, Clone)]
pub struct ArchiveInfo {
    /// PPMO format version byte.
    pub version: u8,
    /// `true` if the archive header has [`FLAG_PARALLEL`](crate::format::FLAG_PARALLEL)
    /// set, i.e. the compressor was asked to run its block pass in parallel.
    pub parallel: bool,
    /// Number of blocks in the archive.
    pub block_count: u32,
    /// Original (uncompressed) size in bytes.
    pub original_size: u64,
    /// Configured block size in bytes.
    pub block_size: u32,
    /// Total compressed size of the archive in bytes (header + payload).
    pub compressed_size: u64,
    /// Compression ratio (`original_size / compressed_size`); `1.0` for an
    /// empty archive.
    pub ratio: f64,
    /// Space saved as a fraction in `0.0..=1.0` (`1 - compressed/original`);
    /// `0.0` for an empty archive.
    pub space_saving: f64,
}

/// Read an archive's metadata without decompressing any block payloads.
///
/// This parses and CRC-checks the fixed-size part of the header (its own
/// CRC32 covers bytes 0..22). The block directory is consistency-checked —
/// its lengths must add up to the header's size and fill the input exactly —
/// but there is no checksum over the directory itself, and no block payload
/// is read. Use [`verify`] for a full integrity check.
pub fn inspect(input: &[u8]) -> Result<ArchiveInfo, EngineError> {
    let (header, _directory, _data_offset) = read_header(input)?;

    let compressed_size = input.len() as u64;
    let original_size = header.original_size;

    let (ratio, space_saving) = if original_size == 0 || compressed_size == 0 {
        (1.0, 0.0)
    } else {
        let ratio = original_size as f64 / compressed_size as f64;
        let saving = 1.0 - (compressed_size as f64 / original_size as f64);
        (ratio, saving)
    };

    Ok(ArchiveInfo {
        version: crate::format::VERSION,
        parallel: header.flags & crate::format::FLAG_PARALLEL != 0,
        block_count: header.block_count,
        original_size,
        block_size: header.block_size,
        compressed_size,
        ratio,
        space_saving,
    })
}

/// Fully verify the integrity of a PPMO archive, within the default
/// [`DecodeLimits`].
///
/// Every block is decompressed and its CRC32 is compared against the value
/// stored in the block directory. The decompressed bytes are discarded as
/// the pass proceeds, so peak memory stays bounded by a single block rather
/// than the whole output.
///
/// Returns the validated [`ArchiveInfo`] on success, or the first
/// [`EngineError`] encountered. Like [`crate::decompress`], it answers any
/// input with `Ok` or `Err`.
pub fn verify(input: &[u8]) -> Result<ArchiveInfo, EngineError> {
    verify_with_limits(input, &DecodeLimits::default())
}

/// [`verify`] with limits of the caller's choosing.
pub fn verify_with_limits(input: &[u8], limits: &DecodeLimits) -> Result<ArchiveInfo, EngineError> {
    let (header, directory, mut data_offset) = read_header(input)?;
    limits.check(&header, &directory)?;

    for entry in &directory {
        // `read_header` has checked that the blocks fill the input exactly,
        // and that their lengths add up to the size in the header.
        let end = data_offset + entry.compressed_len as usize;
        let raw = decompress_block(&input[data_offset..end], entry.uncompressed_len as usize)?;
        if crc32(&raw) != entry.crc32 {
            return Err(EngineError::ChecksumMismatch);
        }
        data_offset = end;
        // `raw` is dropped here, keeping peak memory to a single block.
    }

    inspect(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compress, CompressOptions};

    fn opts() -> CompressOptions {
        CompressOptions {
            parallel: false,
            ..Default::default()
        }
    }

    #[test]
    fn inspect_reports_sizes() {
        let data = vec![0xABu8; 200_000];
        let compressed = compress(&data, &opts()).unwrap();
        let meta = inspect(&compressed).unwrap();

        assert_eq!(meta.original_size, 200_000);
        assert_eq!(meta.compressed_size, compressed.len() as u64);
        assert_eq!(meta.block_size, 65536);
        assert_eq!(meta.block_count, 4); // 200_000 / 65_536 -> 4 blocks
        assert!(meta.ratio > 1.0);
        assert!(meta.space_saving > 0.0 && meta.space_saving < 1.0);
        assert_eq!(meta.version, crate::format::VERSION);
    }

    #[test]
    fn inspect_empty_archive() {
        let compressed = compress(b"", &opts()).unwrap();
        let meta = inspect(&compressed).unwrap();
        assert_eq!(meta.original_size, 0);
        assert_eq!(meta.block_count, 0);
        assert_eq!(meta.ratio, 1.0);
        assert_eq!(meta.space_saving, 0.0);
    }

    #[test]
    fn verify_accepts_valid_archive() {
        let data = b"OpenPresser integrity check works end to end.".repeat(500);
        let compressed = compress(&data, &opts()).unwrap();
        let meta = verify(&compressed).unwrap();
        assert_eq!(meta.original_size, data.len() as u64);
    }

    #[test]
    fn verify_detects_corruption() {
        let data = b"corrupt me please".repeat(2000);
        let mut compressed = compress(&data, &opts()).unwrap();
        // Flip a byte deep inside the block payload, past the header/directory.
        let last = compressed.len() - 1;
        compressed[last] ^= 0xFF;
        // Either a CRC mismatch or a decode error is acceptable; it must not
        // silently succeed.
        assert!(verify(&compressed).is_err());
    }

    #[test]
    fn verify_detects_truncation() {
        let data = vec![7u8; 100_000];
        let compressed = compress(&data, &opts()).unwrap();
        let truncated = &compressed[..compressed.len() - 5];
        assert!(verify(truncated).is_err());
    }
}
