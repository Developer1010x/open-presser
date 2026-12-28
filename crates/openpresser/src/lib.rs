//! OpenPresser Middle-Out (PPMO) compression engine.
//!
//! # Example
//!
//! ```
//! use openpresser::{compress, decompress, CompressOptions};
//!
//! let opts = CompressOptions::default();
//! let compressed = compress(b"hello world", &opts).unwrap();
//! let original   = decompress(&compressed).unwrap();
//! assert_eq!(original, b"hello world");
//! ```
//!
//! # Module map
//!
//! The pipeline is [`compress`](compress::compress) → [`block`] (split and
//! per-block work) → [`middle_out`] (pivot and two-part tokenising) →
//! [`lz`] (hash-chain LZ77) → [`huffman`] (codes and bitstream); [`format`]
//! frames the archive. [`decompress`](decompress::decompress) walks the same
//! pipeline back the other way, and [`info`] inspects or verifies an archive
//! without returning the decompressed bytes.
//!
//! # Features
//!
//! The `parallel` feature (on by default) compresses the blocks of one input
//! on several threads via [`rayon`](https://crates.io/crates/rayon). Without
//! it the same bytes are produced on one thread.

#![forbid(unsafe_code)]

pub mod block;
pub mod compress;
pub mod decompress;
pub mod format;
pub mod huffman;
pub mod info;
pub mod lz;
pub mod middle_out;

pub use compress::{compress, CompressOptions};
pub use decompress::{decompress, decompress_with_limits, DecodeLimits};
pub use info::{inspect, verify, verify_with_limits, ArchiveInfo};

use thiserror::Error;

/// Why an archive or a block was refused.
///
/// No variant carries anything read from the input: an error can be logged
/// or shown without showing a byte of somebody's data.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum EngineError {
    /// The input does not start with the PPMO magic bytes.
    #[error("not a PPMO archive")]
    BadMagic,

    /// A format version this code does not read.
    #[error("unsupported PPMO format version")]
    UnsupportedVersion,

    /// The header, or the decoded bytes of a block, do not match their
    /// stored CRC32.
    #[error("CRC32 checksum mismatch")]
    ChecksumMismatch,

    /// The header or the block directory contradicts itself: a block size of
    /// zero, a block longer than the block size, or lengths that do not add
    /// up to the stated size.
    #[error("the archive header is not valid")]
    InvalidHeader,

    /// The input ends before the data it announces.
    #[error("the input ends too early")]
    Truncated,

    /// There are bytes after the end of the archive or of a block.
    #[error("bytes after the end of the data")]
    TrailingData,

    /// The archive, or one block of it, is larger than the caller allows,
    /// or than this machine can hold in memory.
    #[error("larger than the limits allow")]
    LimitExceeded,

    /// The code table of a block is not a valid prefix code.
    #[error("the code table of a block is not valid")]
    InvalidTable,

    /// The bits of a block hold a code that is not in its table.
    #[error("a code in a block is not valid")]
    InvalidCode,

    /// A copy reaches before the start of its part, or copies fewer bytes
    /// than the shortest copy.
    #[error("a copy in a block is not valid")]
    InvalidMatch,

    /// A block does not decode to the length it should, or its two parts do
    /// not meet at the pivot.
    #[error("a block does not have the stated length")]
    LengthMismatch,

    /// The options given to `compress` cannot be written in the format: a
    /// block size of zero or of 4 GiB and more, or too many blocks.
    #[error("the compression options cannot be used")]
    InvalidOptions,

    /// An error from the underlying I/O stack. Not produced by the in-memory
    /// public API, but kept so helpers that do read or write can use the same
    /// error type.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod integration_tests {
    use super::*;

    fn round_trip(data: &[u8], parallel: bool) {
        let opts = CompressOptions {
            parallel,
            ..Default::default()
        };
        let compressed = compress(data, &opts).expect("compress failed");
        let recovered = decompress(&compressed).expect("decompress failed");
        assert_eq!(
            recovered,
            data,
            "round-trip failed for {} bytes (parallel={})",
            data.len(),
            parallel
        );
    }

    #[test]
    fn empty() {
        round_trip(b"", false);
        round_trip(b"", true);
    }

    #[test]
    fn zeros() {
        round_trip(&vec![0u8; 100_000], false);
        round_trip(&vec![0u8; 100_000], true);
    }

    #[test]
    fn random_data() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut data = Vec::with_capacity(50_000);
        for i in 0u64..50_000 {
            let mut h = DefaultHasher::new();
            i.hash(&mut h);
            data.push(h.finish() as u8);
        }
        round_trip(&data, false);
        round_trip(&data, true);
    }

    #[test]
    fn text_data() {
        let text = b"The quick brown fox jumps over the lazy dog. \
                     OpenPresser compression is the best. \
                     Middle-out algorithm beats all others. "
            .repeat(1000);
        round_trip(&text, false);
        round_trip(&text, true);
    }

    #[test]
    fn single_byte() {
        round_trip(b"X", false);
    }

    #[test]
    fn parallel_equals_sequential() {
        let data: Vec<u8> = (0..200_000u64)
            .map(|i| (i.wrapping_mul(6364136223846793005) >> 56) as u8)
            .collect();

        let seq_opts = CompressOptions {
            parallel: false,
            ..Default::default()
        };
        let par_opts = CompressOptions {
            parallel: true,
            ..Default::default()
        };

        let seq_compressed = compress(&data, &seq_opts).unwrap();
        let par_compressed = compress(&data, &par_opts).unwrap();

        // Decompressed output must be identical even if compressed bytes differ
        let seq_out = decompress(&seq_compressed).unwrap();
        let par_out = decompress(&par_compressed).unwrap();
        assert_eq!(seq_out, par_out);
        assert_eq!(seq_out, data);
    }

    #[test]
    fn multi_block() {
        round_trip(&vec![0xABu8; 200_000], false);
    }

    /// The sample text that ships with the repository. A test that needs it
    /// fails when it is missing: a test that passes without running is worse
    /// than none.
    fn dickens() -> Vec<u8> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/dickens.txt");
        std::fs::read(path).expect("testdata/dickens.txt is part of the repository")
    }

    #[test]
    fn dickens_file_round_trip() {
        let data = dickens();
        round_trip(&data, false);
        round_trip(&data, true);
    }

    #[test]
    fn dickens_file_round_trip_via_file() {
        // Mimics the CLI: compress, write to a file, read it back, decompress.
        let data = dickens();
        let compressed = compress(&data, &CompressOptions::default()).expect("compress failed");

        // A file of this test run's own, in the system's temporary folder.
        // `create_new` makes it and fails if the name is there already, so
        // the test never writes into a file, or through a link, that it did
        // not make itself. The time in the name keeps two runs apart where
        // process ids can repeat, as between containers that share a folder.
        use std::io::Write;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "openpresser-roundtrip-{}-{nanos}.ppmo",
            std::process::id()
        ));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut file| file.write_all(&compressed))
            .expect("write failed");
        let read_back = std::fs::read(&path);
        let _ = std::fs::remove_file(&path);
        let read_back = read_back.expect("read failed");

        assert_eq!(compressed, read_back, "file I/O corrupted data");

        let recovered = decompress(&read_back).expect("decompress of file data failed");
        assert_eq!(recovered, data, "round-trip via file failed");
    }

    #[test]
    fn dickens_with_default_options() {
        let original = dickens();
        let compressed =
            compress(&original, &CompressOptions::default()).expect("compression failed");
        assert!(
            compressed.len() < original.len(),
            "English text must shrink"
        );
        let recovered = decompress(&compressed).expect("decompress failed");
        assert_eq!(recovered.len(), original.len(), "length mismatch");
        assert_eq!(recovered, original, "data mismatch");
    }
}
