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

use crate::format::{VERSION_1, VERSION_2};
use crate::huffman::{decode_tokens_into, read_table_into, HuffmanTable, TokenCoder};
use crate::lz::{tokenise_lazy_into, HashChain, Token};
use crate::middle_out::{decode_parts, encode_parts};
use crate::v2;
use crate::EngineError;

/// How the bytes of a coded block are to be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    /// Matched and Huffman-coded, in the form of format version 2: two
    /// code tables, then the bits.
    Packed,
    /// The plain bytes as they are. Used when coding would not make the
    /// block smaller, so that data which does not compress (a photo, a zip
    /// file, random bytes) never grows.
    Stored,
}

impl BlockKind {
    /// The byte that stands in front of a block of this kind in an archive
    /// of format version 2.
    pub const fn byte(self) -> u8 {
        match self {
            BlockKind::Stored => 0,
            BlockKind::Packed => 1,
        }
    }

    /// The kind a byte in front of a block stands for, if any.
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(BlockKind::Stored),
            1 => Some(BlockKind::Packed),
            _ => None,
        }
    }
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
    coder_v2: v2::Coder,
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
            coder_v2: v2::Coder::new(),
        }
    }

    /// The packed form of format version 1 of `src`, written over `out`:
    /// what [`block::compress_block`](crate::block::compress_block) returns,
    /// and what an archive of version 1 holds for the block. It can be
    /// longer than `src`.
    ///
    /// # Panics
    ///
    /// Panics if `src` is longer than `u32::MAX` bytes: the packed form
    /// holds the pivot in 32 bits.
    // Hidden: only the tests and fuzz targets call it directly.
    #[doc(hidden)]
    pub fn pack_block_v1(&mut self, src: &[u8], out: &mut Vec<u8>) {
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

    /// Packs `src` in the form of format version 2 and leaves the result in
    /// `out`, which is emptied first: one stream of tokens for the whole
    /// block, found with lazy matching, lengths and distances Huffman
    /// coded. The result can be longer than `src` when `src` does not
    /// compress; [`compress_block`](Self::compress_block) deals with that.
    ///
    /// After the first call with a block of some size, a call with a block
    /// that is not larger takes no memory, as long as `out` has kept its
    /// room.
    ///
    /// # Panics
    ///
    /// If `src` is longer than `u32::MAX` bytes.
    // Hidden: only the tests and fuzz targets call it directly.
    #[doc(hidden)]
    pub fn pack_block(&mut self, src: &[u8], out: &mut Vec<u8>) {
        out.clear();
        self.pack_after(src, out);
    }

    /// [`pack_block`](Self::pack_block), added to what `out` holds.
    fn pack_after(&mut self, src: &[u8], out: &mut Vec<u8>) {
        assert!(
            src.len() as u64 <= u64::from(u32::MAX),
            "a block of more than u32::MAX bytes"
        );
        self.tokens.clear();
        self.tokens.reserve(src.len());
        // Room for the worst case, and for the block as it is with the byte
        // in front of it, which is what takes its place then.
        out.reserve(v2::Coder::largest_output(src.len()).max(src.len() + 1));
        self.chain.reserve(src.len());

        tokenise_lazy_into(&mut self.chain, src, self.max_depth, &mut self.tokens);
        self.coder_v2.encode_into(&self.tokens, out);
    }

    /// Compresses `src` into `out`, which is emptied first, and says in
    /// which form: [`BlockKind::Packed`] when that is shorter than `src`,
    /// and `src` as it is when not. So `out` is never longer than `src`.
    ///
    /// After the first call with a block of some size, a call with a block
    /// that is not larger takes no memory, as long as `out` has kept its
    /// room.
    ///
    /// # Panics
    ///
    /// If `src` is longer than `u32::MAX` bytes.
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

    /// A block as it stands in an archive of `version`, left in `out`. For
    /// version 2 that is the byte for its kind and then the block,
    /// [`compress_block`](Self::compress_block)'s choice of the two forms.
    pub(crate) fn archive_block(&mut self, version: u8, src: &[u8], out: &mut Vec<u8>) {
        if version == VERSION_1 {
            return self.pack_block_v1(src, out);
        }
        out.clear();
        out.push(BlockKind::Packed.byte());
        self.pack_after(src, out);
        if out.len() > src.len() {
            out.clear();
            out.push(BlockKind::Stored.byte());
            out.extend_from_slice(src);
        }
    }
}

/// Restores blocks, one after another, in memory taken once.
///
/// Every input is answered with `Ok` or `Err`: no input makes a call panic,
/// loop without end, or take memory beyond `expected_len` plus working
/// memory of about the same.
///
/// The checks are those of the block itself. The caller is responsible for
/// the invariants of whatever frames it: in an archive, a packed block is
/// strictly shorter than its data (otherwise the writer stores it), and
/// [`decompress`](crate::decompress) enforces that; a direct call to
/// `decompress_block(BlockKind::Packed, ...)` does not, because
/// [`Encoder::pack_block`] is also called for input a block would not
/// shrink, and the two together must agree.
pub struct Decoder {
    table: HuffmanTable,
    lengths_map: Vec<u8>,
    tokens: Vec<Token>,
    reader_v2: v2::Reader,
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
            reader_v2: v2::Reader::new(),
        }
    }

    /// Restores one block into `out`, which is emptied first and holds
    /// exactly `expected_len` bytes after `Ok`. After `Err` it is empty.
    ///
    /// `expected_len` is the caller's: it bounds the memory this call takes
    /// and the work it does. Give it the length the block is known to have,
    /// checked against the caller's own limits, not a number taken from the
    /// block itself.
    ///
    /// Memory for the output is taken once the block's tables have been
    /// read and found valid: room for `expected_len` bytes, or for the most
    /// the bytes of `src` can stand for (1,032 for each), whichever is
    /// less. So a short block cannot make this call take much, whatever
    /// length is expected of it.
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
            BlockKind::Packed => self.unpack_v2(src, expected_len, out),
        }
    }

    /// Decodes a block packed in the form of format version 1 (what
    /// [`Encoder::pack_block_v1`] leaves) into `out`, which is emptied
    /// first. The same checks as [`decompress_block`](Self::decompress_block).
    // Hidden: only the tests and fuzz targets call it directly.
    #[doc(hidden)]
    pub fn decompress_block_v1(
        &mut self,
        src: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), EngineError> {
        out.clear();
        self.unpack(src, expected_len, out)
    }

    /// A block as it stands in an archive of `version`, decoded into `out`.
    pub(crate) fn archive_block(
        &mut self,
        version: u8,
        src: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), EngineError> {
        if version == VERSION_1 {
            return self.decompress_block_v1(src, expected_len, out);
        }
        debug_assert_eq!(version, VERSION_2);
        let Some((&kind, body)) = src.split_first() else {
            return Err(EngineError::Truncated);
        };
        let Some(kind) = BlockKind::from_byte(kind) else {
            return Err(EngineError::InvalidHeader);
        };
        // A packed block is shorter than its data, or it would have been
        // kept as it is. The directory allows the data's length and one
        // byte for any block; this is the other half of that rule.
        if kind == BlockKind::Packed && body.len() >= expected_len {
            return Err(EngineError::InvalidHeader);
        }
        self.decompress_block(kind, body, expected_len, out)
    }

    /// A block in the packed form of version 2. After an error `out` is
    /// empty.
    fn unpack_v2(
        &mut self,
        src: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), EngineError> {
        let done = self.reader_v2.decode_into(src, expected_len, out);
        if done.is_err() {
            // Part of a block is not a block.
            out.clear();
        }
        done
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
