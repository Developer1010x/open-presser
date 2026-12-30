//! One block at a time, in memory that is taken once.
//!
//! [`compress`](crate::compress) and [`decompress`](crate::decompress) take
//! a whole input and give a whole output. [`Encoder`] and [`Decoder`] take
//! one block and give one block, and keep their working memory from one
//! call to the next: the match finder's tables, the token list, the code
//! table. A caller that reads a block, codes it and sends it on never holds
//! more than that block, however long the input is.
//!
//! ```
//! use openpresser::{BlockKind, Decoder, Encoder};
//!
//! let mut encoder = Encoder::new(32);
//! let mut decoder = Decoder::new();
//! let (mut coded, mut back) = (Vec::new(), Vec::new());
//!
//! for block in [&b"abracadabra abracadabra abracadabra"[..], &[7u8, 1, 9]] {
//!     let kind = encoder.compress_block(block, &mut coded);
//!     // Send `kind`, `block.len()` and `coded` to the other side, which does:
//!     decoder.decompress_block(kind, &coded, block.len(), &mut back).unwrap();
//!     assert_eq!(back, block);
//! }
//! ```
//!
//! The block does not say how long it is when decoded, nor which kind it
//! is: the caller carries both beside it, as the block directory of an
//! archive does.

use crate::huffman::{decode_tokens_into, read_table_into, HuffmanTable, TokenCoder};
use crate::lz::{HashChain, Token};
use crate::middle_out::{decode_parts, encode_parts};
use crate::EngineError;

/// How the bytes of a coded block are to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// Matched and Huffman-coded: pivot, token count, code table, bits.
    Packed,
    /// The plain bytes as they are. Used when coding would not make the
    /// block smaller, so that data which does not compress (a photo, a zip
    /// file, random bytes) never grows.
    Stored,
}

/// Compresses blocks, one after another, in memory taken once.
///
/// After the first block, a block of the same length or shorter takes no
/// memory from the allocator, given an output buffer that was used before.
pub struct Encoder {
    max_depth: usize,
    chain: HashChain,
    tokens: Vec<Token>,
    coder: TokenCoder,
}

impl Encoder {
    /// An encoder that looks at up to `max_depth` earlier positions for
    /// every match, as [`CompressOptions::max_depth`](crate::CompressOptions)
    /// does. 0 or 1 finds no matches.
    pub fn new(max_depth: usize) -> Self {
        Self {
            max_depth,
            chain: HashChain::new(0, max_depth),
            tokens: Vec::new(),
            coder: TokenCoder::new(),
        }
    }

    /// The packed form of `src`, written over `out`: what
    /// [`block::compress_block`](crate::block::compress_block) returns, and
    /// what an archive holds for the block. It can be longer than `src`.
    ///
    /// # Panics
    ///
    /// Panics if `src` is longer than `u32::MAX` bytes: the packed form
    /// holds the pivot in 32 bits.
    pub fn pack_block(&mut self, src: &[u8], out: &mut Vec<u8>) {
        assert!(
            src.len() as u64 <= u64::from(u32::MAX),
            "a block of more than u32::MAX bytes"
        );
        out.clear();
        self.tokens.clear();
        // Room for the worst case at once, so that a later block of the
        // same length never has to ask for more: every byte its own token.
        self.tokens.reserve(src.len());
        out.reserve(8 + TokenCoder::largest_output(src.len()));
        // The block is searched in two parts, and where it is cut depends on
        // what is in it: room for the longest part there can be.
        self.chain.reserve(src.len());

        let (pivot, left_count) =
            encode_parts(&mut self.chain, src, self.max_depth, &mut self.tokens);
        out.extend_from_slice(&(pivot as u32).to_le_bytes());
        out.extend_from_slice(&(left_count as u32).to_le_bytes());
        self.coder.encode_into(&self.tokens, out);
    }

    /// `src` in whichever form is smaller, written over `out`: packed if
    /// that saves at least one byte, else the plain bytes. Give the returned
    /// kind to [`Decoder::decompress_block`] together with `src.len()`.
    ///
    /// # Panics
    ///
    /// As [`pack_block`](Self::pack_block).
    pub fn compress_block(&mut self, src: &[u8], out: &mut Vec<u8>) -> BlockKind {
        self.pack_block(src, out);
        if out.len() < src.len() {
            BlockKind::Packed
        } else {
            out.clear();
            out.extend_from_slice(src);
            BlockKind::Stored
        }
    }
}

/// Restores blocks, one after another, in memory taken once.
///
/// Every input is answered with `Ok` or `Err`, as
/// [`decompress`](crate::decompress) answers: the same checks are made, in
/// the same order.
pub struct Decoder {
    table: HuffmanTable,
    lengths_map: Vec<u8>,
    tokens: Vec<Token>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    /// A decoder with no working memory yet. It takes it at the first
    /// block.
    pub fn new() -> Self {
        Self {
            table: HuffmanTable::empty(0),
            lengths_map: Vec::new(),
            tokens: Vec::new(),
        }
    }

    /// Restores one block into `out`, which is emptied first and holds
    /// exactly `expected_len` bytes after `Ok`. After `Err` it is empty.
    ///
    /// `expected_len` is the caller's: it bounds the memory this call takes
    /// and the work it does. Give it the length the block is known to have,
    /// checked against the caller's own limits, not a number taken from the
    /// block itself. No memory is taken for the output until the block has
    /// been judged in full.
    pub fn decompress_block(
        &mut self,
        kind: BlockKind,
        src: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), EngineError> {
        out.clear();
        match kind {
            BlockKind::Stored => {
                if src.len() != expected_len {
                    return Err(EngineError::LengthMismatch);
                }
                out.try_reserve_exact(expected_len)
                    .map_err(|_| EngineError::LimitExceeded)?;
                out.extend_from_slice(src);
                Ok(())
            }
            BlockKind::Packed => self.unpack(src, expected_len, out),
        }
    }

    fn unpack(
        &mut self,
        src: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), EngineError> {
        let Some(head) = src.get(..8) else {
            return Err(EngineError::Truncated);
        };
        let pivot = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let left_count = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if pivot > expected_len {
            return Err(EngineError::LengthMismatch);
        }

        let table_len = read_table_into(&src[8..], &mut self.lengths_map, &mut self.table)?;
        // `read_table_into` read that many bytes, so they are there.
        let bits = &src[8 + table_len..];

        decode_tokens_into(&self.table, bits, expected_len, &mut self.tokens)?;

        if left_count > self.tokens.len() {
            return Err(EngineError::LengthMismatch);
        }
        let (left, right) = self.tokens.split_at(left_count);
        decode_parts(pivot, left, right, expected_len, out)
    }
}
