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
//! The pipeline is [`compress`](compress::compress) → [`block`] (split
//! into blocks) → [`codec`] (one block: [`Encoder`], [`Decoder`]) → [`lz`]
//! (hash-chain LZ77) → [`huffman`] (codes and bitstream); [`format`] frames
//! the archive. [`decompress`](decompress::decompress) walks the same
//! pipeline back the other way, [`stream`] does both through `Write` and
//! `Read`, and [`info`] inspects or verifies an archive without returning
//! the decompressed bytes.
//!
//! Archives are written in format version 2. Version 1, which split each
//! block at a pivot (the "middle-out" of the name), is still read, and
//! [`compress_v1`] still writes it.
//!
//! # Features
//!
//! The `parallel` feature (on by default) compresses the blocks of one input
//! on several threads via [`rayon`](https://crates.io/crates/rayon). Without
//! it the same bytes are produced on one thread.

#![forbid(unsafe_code)]

pub mod block;
pub mod codec;
pub mod compress;
pub mod decompress;
pub mod format;
pub mod huffman;
pub mod info;
pub mod lz;
pub(crate) mod middle_out;
pub mod stream;
mod v2;

pub use codec::{BlockKind, Decoder, Encoder};
pub use compress::{compress, compress_v1, CompressOptions};
pub use decompress::{decompress, decompress_with_limits, DecodeLimits};
pub use info::{inspect, verify, verify_with_limits, ArchiveInfo};
pub use stream::{compress_stream, decompress_stream, ArchiveReader, ArchiveWriter};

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
