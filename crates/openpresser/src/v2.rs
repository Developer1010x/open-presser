//! Version 2 of the packed form of a block.
//!
//! Version 1 wrote every distance as a plain 16 bits and gave each of the
//! 255 match lengths a symbol of its own. Version 2 codes both the way
//! DEFLATE does: a length or a distance is a *slot* (a range of values) and
//! some extra bits that say where in the range it is. The slots are Huffman
//! coded, lengths together with the literal bytes, distances with a table
//! of their own. Small distances are far more common than large ones, and
//! now cost fewer bits.
//!
//! A block is one stream of tokens from its first byte to its last. There
//! is no pivot in the format: a copy may reach back to anything that came
//! before it in the block.
//!
//! Layout of a packed block:
//!
//! ```text
//!   36 bytes   which of the 286 literal/length symbols have a code
//!              (bit i of byte i/8, lowest bit first; the 2 bits left are 0)
//!    4 bytes   the same for the 30 distance symbols (the 2 bits left are 0)
//!   n nibbles  the code length, 1 to 15, of each symbol that has a code:
//!              literal/length symbols in order, then distance symbols;
//!              high nibble of a byte first; a nibble left over is 0
//!   the rest   the tokens, most significant bit first, ended by symbol 256
//! ```
//!
//! Literal/length symbols: `0..=255` a byte; `256` the end of the block;
//! `257..=285` a length slot, followed by that slot's extra bits, then a
//! distance symbol and its extra bits.
//!
//! A copy is 3 to 258 bytes long and starts 1 to 32,768 bytes back. (The
//! encoder here makes none shorter than four bytes; a reader must take
//! three.)

use crate::huffman::{
    choose_lengths_with, BitReader, BitWriter, HuffmanTable, LengthScratch, MAX_CODE_LEN,
};
use crate::lz::Token;
use crate::EngineError;

/// How many literal/length symbols there are, and which one ends a block.
const LIT_SYMBOLS: usize = 286;
const END: u16 = 256;
const DIST_SYMBOLS: usize = 30;
/// Bytes of the two "has a code" bitmaps.
const LIT_MAP: usize = 36;
const DIST_MAP: usize = 4;

/// First length of each length slot, and how many extra bits follow it.
const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// First distance of each distance slot, and how many extra bits follow it.
const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// The slot a length of 3 to 258 is in.
fn length_slot(length: u16) -> usize {
    // 258 has a slot of its own; below it, the last slot that starts at or
    // before the length.
    LEN_BASE.partition_point(|&base| base <= length) - 1
}

/// The slot a distance of 1 to 32,768 is in.
fn distance_slot(distance: u32) -> usize {
    DIST_BASE.partition_point(|&base| base <= distance) - 1
}

/// Writes tokens in the version 2 form, in working memory taken once.
pub(crate) struct Coder {
    lit_counts: Vec<u64>,
    dist_counts: Vec<u64>,
    lit_lengths: Vec<u8>,
    dist_lengths: Vec<u8>,
    scratch: LengthScratch,
    lit: HuffmanTable,
    dist: HuffmanTable,
}

impl Coder {
    pub(crate) fn new() -> Self {
        let mut lit = HuffmanTable::empty(LIT_SYMBOLS);
        lit.lengths.reserve(LIT_SYMBOLS);
        let mut dist = HuffmanTable::empty(DIST_SYMBOLS);
        dist.lengths.reserve(DIST_SYMBOLS);
        Self {
            lit_counts: Vec::with_capacity(LIT_SYMBOLS),
            dist_counts: Vec::with_capacity(DIST_SYMBOLS),
            lit_lengths: Vec::with_capacity(LIT_SYMBOLS),
            dist_lengths: Vec::with_capacity(DIST_SYMBOLS),
            scratch: LengthScratch::new(),
            lit,
            dist,
        }
    }

    /// The most bytes [`encode_into`](Self::encode_into) can add for
    /// `tokens` tokens: the bitmaps, a nibble for every symbol, 48 bits for
    /// each token (two codes of 15 bits, 5 and 13 extra bits), and the end.
    pub(crate) fn largest_output(tokens: usize) -> usize {
        LIT_MAP + DIST_MAP + (LIT_SYMBOLS + DIST_SYMBOLS).div_ceil(2) + tokens.saturating_mul(6) + 2
    }

    /// Adds the version 2 form of `tokens` to the end of `out`. Every copy
    /// in `tokens` is 3 to 258 bytes long and 1 to 32,768 bytes back.
    pub(crate) fn encode_into(&mut self, tokens: &[Token], out: &mut Vec<u8>) {
        self.lit_counts.clear();
        self.lit_counts.resize(LIT_SYMBOLS, 0);
        self.dist_counts.clear();
        self.dist_counts.resize(DIST_SYMBOLS, 0);
        for token in tokens {
            match token {
                Token::Literal(byte) => self.lit_counts[*byte as usize] += 1,
                Token::Match { distance, length } => {
                    self.lit_counts[257 + length_slot(*length)] += 1;
                    self.dist_counts[distance_slot(u32::from(*distance))] += 1;
                }
            }
        }
        self.lit_counts[END as usize] += 1;

        // The end symbol was counted, so there is always a literal table.
        choose_lengths_with(
            &self.lit_counts,
            None,
            &mut self.scratch,
            &mut self.lit_lengths,
        );
        self.lit.rebuild(&self.lit_lengths, false);
        // No copy in the block: no distance table at all.
        choose_lengths_with(
            &self.dist_counts,
            None,
            &mut self.scratch,
            &mut self.dist_lengths,
        );
        self.dist.rebuild(&self.dist_lengths, false);

        // Which symbols have a code.
        let start = out.len();
        out.resize(start + LIT_MAP + DIST_MAP, 0);
        for &(symbol, _) in &self.lit.lengths {
            out[start + symbol as usize / 8] |= 1 << (symbol % 8);
        }
        for &(symbol, _) in &self.dist.lengths {
            out[start + LIT_MAP + symbol as usize / 8] |= 1 << (symbol % 8);
        }
        // Their code lengths, a nibble each, in order of symbol.
        let lengths = self
            .lit_lengths
            .iter()
            .chain(self.dist_lengths.iter())
            .filter(|&&length| length > 0);
        let mut half: Option<u8> = None;
        for &length in lengths {
            match half.take() {
                None => half = Some(length << 4),
                Some(high) => out.push(high | length),
            }
        }
        if let Some(high) = half {
            out.push(high);
        }

        let mut bits = BitWriter::appending_to(std::mem::take(out));
        for token in tokens {
            match token {
                Token::Literal(byte) => {
                    let (code, len) = self.lit.encode_symbol(u16::from(*byte));
                    bits.write_bits(code, len);
                }
                Token::Match { distance, length } => {
                    let slot = length_slot(*length);
                    let (code, len) = self.lit.encode_symbol(257 + slot as u16);
                    bits.write_bits(code, len);
                    bits.write_bits(u32::from(*length - LEN_BASE[slot]), LEN_EXTRA[slot]);

                    let distance = u32::from(*distance);
                    let slot = distance_slot(distance);
                    let (code, len) = self.dist.encode_symbol(slot as u16);
                    bits.write_bits(code, len);
                    bits.write_bits(distance - DIST_BASE[slot], DIST_EXTRA[slot]);
                }
            }
        }
        let (code, len) = self.lit.encode_symbol(END);
        bits.write_bits(code, len);
        *out = bits.finish();
    }
}

/// Reads tokens in the version 2 form, in working memory taken once.
pub(crate) struct Reader {
    lit_lengths: Vec<u8>,
    dist_lengths: Vec<u8>,
    lit: HuffmanTable,
    dist: HuffmanTable,
}

impl Reader {
    pub(crate) fn new() -> Self {
        Self {
            lit_lengths: Vec::new(),
            dist_lengths: Vec::new(),
            lit: HuffmanTable::empty(0),
            dist: HuffmanTable::empty(0),
        }
    }

    /// Reads the two tables at the start of `src`. Returns how many bytes
    /// they took.
    ///
    /// Checked before anything is built: no bit set for a symbol that does
    /// not exist; every code length 1 to 15; for each table, not more codes
    /// than their lengths have room for; the end symbol has a code; a
    /// nibble left over is zero.
    fn read_tables(&mut self, src: &[u8]) -> Result<usize, EngineError> {
        let Some(maps) = src.get(..LIT_MAP + DIST_MAP) else {
            return Err(EngineError::Truncated);
        };
        let (lit_map, dist_map) = maps.split_at(LIT_MAP);
        let has = |map: &[u8], symbol: usize| map[symbol / 8] & (1 << (symbol % 8)) != 0;
        // The bits past the last symbol of each map.
        if (LIT_SYMBOLS..LIT_MAP * 8).any(|bit| has(lit_map, bit))
            || (DIST_SYMBOLS..DIST_MAP * 8).any(|bit| has(dist_map, bit))
        {
            return Err(EngineError::InvalidTable);
        }
        let codes = maps
            .iter()
            .map(|byte| byte.count_ones() as usize)
            .sum::<usize>();
        let table_end = LIT_MAP + DIST_MAP + codes.div_ceil(2);
        let Some(nibbles) = src.get(LIT_MAP + DIST_MAP..table_end) else {
            return Err(EngineError::Truncated);
        };
        let mut next = 0;
        let mut nibble = || {
            let byte = nibbles[next / 2];
            let value = if next % 2 == 0 {
                byte >> 4
            } else {
                byte & 0x0F
            };
            next += 1;
            value
        };

        for (lengths, map, symbols) in [
            (&mut self.lit_lengths, lit_map, LIT_SYMBOLS),
            (&mut self.dist_lengths, dist_map, DIST_SYMBOLS),
        ] {
            lengths.clear();
            lengths.resize(symbols, 0);
            // Each code of length n takes 2^(15 - n) of the 2^15 places.
            let mut places: u32 = 0;
            for (symbol, length) in lengths.iter_mut().enumerate() {
                if has(map, symbol) {
                    *length = nibble();
                    if *length == 0 {
                        return Err(EngineError::InvalidTable);
                    }
                    places += 1u32 << (MAX_CODE_LEN - *length as usize);
                }
            }
            if places > 1u32 << MAX_CODE_LEN {
                return Err(EngineError::InvalidTable);
            }
        }
        if self.lit_lengths[END as usize] == 0 || (codes % 2 == 1 && nibble() != 0) {
            return Err(EngineError::InvalidTable);
        }

        self.lit.rebuild(&self.lit_lengths, true);
        self.dist.rebuild(&self.dist_lengths, true);
        Ok(table_end)
    }

    /// The most bytes a packed block of `packed_len` bytes can stand for.
    /// The shortest token that is a copy takes two bits (a code of one bit
    /// for its length, one for its distance) and makes at most 258 bytes:
    /// 1,032 bytes for each byte of input.
    pub(crate) fn largest_plain_len(packed_len: usize) -> usize {
        packed_len.saturating_mul(1032)
    }

    /// Decodes one packed block to the end of `out`, which the caller has
    /// emptied. The block must make exactly `expected_len` bytes.
    ///
    /// One pass, and every token is checked before it is carried out: a
    /// copy must start inside what the block has made so far, and nothing
    /// may take the block past `expected_len`. The bits must end with the
    /// end symbol and at most seven bits of padding. After an error, what
    /// `out` holds is not the block; the caller empties it.
    ///
    /// Memory: `out` is given room once, for `expected_len` bytes or for
    /// the most this many bytes of input can stand for, whichever is less.
    /// So a block of ten bytes that claims to be 16 MiB costs ten kilobytes.
    pub(crate) fn decode_into(
        &mut self,
        src: &[u8],
        expected_len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), EngineError> {
        let table_end = self.read_tables(src)?;
        let body = &src[table_end..];
        out.try_reserve_exact(expected_len.min(Self::largest_plain_len(body.len())))
            .map_err(|_| EngineError::LimitExceeded)?;
        let mut bits = BitReader::new(body);

        loop {
            // One token is at most 48 bits: two codes of 15, and 5 and 13
            // extra bits. Filled once, the accumulator holds them all.
            bits.fill();
            let (symbol, len) = self.lit.decode_symbol(bits.peek32_filled())?;
            bits.take(len)?;

            if symbol < END {
                if out.len() >= expected_len {
                    return Err(EngineError::LengthMismatch);
                }
                out.push(symbol as u8);
                continue;
            }
            if symbol == END {
                break;
            }
            // The table has no symbol past 285, so this is a length slot.
            let slot = (symbol - 257) as usize;
            let length = (LEN_BASE[slot] + bits.take(LEN_EXTRA[slot])? as u16) as usize;

            let (slot, len) = self.dist.decode_symbol(bits.peek32_filled())?;
            bits.take(len)?;
            let slot = slot as usize;
            // At most 24,577 + 8,191 = 32,768.
            let distance = (DIST_BASE[slot] + bits.take(DIST_EXTRA[slot])?) as usize;

            let made = out.len();
            if distance > made {
                return Err(EngineError::InvalidMatch);
            }
            if length > expected_len - made {
                return Err(EngineError::LengthMismatch);
            }
            // Byte `i` of the copy is the byte at `from + i`. When the copy
            // is longer than its distance it runs into the bytes it is
            // itself making; then as much is copied at a time as is there,
            // which doubles each time round.
            let from = made - distance;
            let mut left = length;
            while left > 0 {
                let step = left.min(out.len() - from);
                out.extend_from_within(from..from + step);
                left -= step;
            }
        }

        if out.len() != expected_len {
            return Err(EngineError::LengthMismatch);
        }
        // Only the padding of the last byte may follow the end symbol, and
        // its bits must be zero. Set bits here would make the block
        // malleable: the same bytes could be written more than one way, and
        // a hash or comparison over the archive would stop meaning what it
        // seems to. Fewer than 8 bits can be at most 7, which `read_bits`
        // takes in one call.
        let padding = bits.bits_left();
        if padding >= 8 {
            return Err(EngineError::TrailingData);
        }
        if padding > 0 && bits.read_bits(padding as u8)? != 0 {
            return Err(EngineError::TrailingData);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_length_and_distance_is_in_the_slot_that_holds_it() {
        for length in 3..=258u16 {
            let slot = length_slot(length);
            let extra = length - LEN_BASE[slot];
            assert!(
                u32::from(extra) < 1 << LEN_EXTRA[slot] || (extra == 0),
                "{length}"
            );
            assert!(slot == 28 || length < LEN_BASE[slot + 1], "{length}");
        }
        // 258 is the last slot, which has no extra bits, though the slot
        // before it could reach it.
        assert_eq!(length_slot(258), 28);
        for distance in 1..=32768u32 {
            let slot = distance_slot(distance);
            assert!(
                distance - DIST_BASE[slot] < 1 << DIST_EXTRA[slot],
                "{distance}"
            );
        }
        assert_eq!(distance_slot(32768), 29);
    }

    #[test]
    fn reading_no_bits_gives_zero_and_moves_nothing() {
        // A slot with no extra bits asks the reader for none. With its
        // accumulator full, that once shifted by 64 bits and panicked.
        let data = [0xFFu8; 16];
        let mut reader = BitReader::new(&data);
        let _ = reader.peek32();
        let before = reader.bits_left();
        assert_eq!(reader.read_bits(0).unwrap(), 0);
        assert_eq!(reader.bits_left(), before);
        assert_eq!(reader.read_bits(8).unwrap(), 0xFF);
    }

    /// Codes `tokens` and decodes them again; the bytes they stand for
    /// must come back.
    fn there_and_back(tokens: &[Token]) {
        // The lists in these tests are valid: every copy points inside
        // what was made before it.
        let mut plain = Vec::new();
        crate::lz::write_tokens(tokens, &mut plain);

        let mut coded = vec![0xAA, 0xBB];
        Coder::new().encode_into(tokens, &mut coded);
        assert!(coded.len() - 2 <= Coder::largest_output(tokens.len()));
        let mut back = Vec::new();
        Reader::new()
            .decode_into(&coded[2..], plain.len(), &mut back)
            .unwrap();
        assert!(back == plain);
        // One byte more or fewer expected: refused.
        for wrong in [plain.len() + 1, plain.len().wrapping_sub(1)] {
            back.clear();
            if wrong != usize::MAX {
                assert!(Reader::new()
                    .decode_into(&coded[2..], wrong, &mut back)
                    .is_err());
            }
        }
    }

    #[test]
    fn tokens_come_back_as_they_went_in() {
        there_and_back(&[]);
        there_and_back(&[Token::Literal(0)]);
        there_and_back(&[
            Token::Literal(b'a'),
            Token::Match {
                distance: 1,
                length: 3,
            },
        ]);
        // 40,000 bytes first, so that every distance has something to
        // point at. Then every length, and both ends of every distance slot.
        let mut tokens: Vec<Token> = (0..40_000u32)
            .map(|i| Token::Literal((i * 7 + i / 251) as u8))
            .collect();
        for length in 3..=258u16 {
            tokens.push(Token::Match {
                distance: 1 + length % 9,
                length,
            });
        }
        for slot in 0..30 {
            for distance in [
                DIST_BASE[slot],
                DIST_BASE[slot] + (1 << DIST_EXTRA[slot]) - 1,
            ] {
                tokens.push(Token::Match {
                    distance: distance as u16,
                    length: 4,
                });
            }
        }
        there_and_back(&tokens);
    }
}
