//! Canonical, length-limited Huffman coding for PPMO blocks.
//!
//! The codec is not DEFLATE: one table covers literals, match lengths and the
//! end-of-block code, and distances are written raw (not Huffman-coded).
//!
//! Symbol space:
//! * `0..=255` — literal byte.
//! * `260..=514` — match of length `symbol - 256` (so lengths `MIN_MATCH..=MAX_MATCH`,
//!   i.e. 4..=258). Followed in the bitstream by a raw 16-bit little-endian distance.
//! * `515` — end-of-block (`EOB`), chosen so it sits one above every match symbol.
//!
//! Code lengths are clamped to 15 bits by the Package-Merge algorithm, and the
//! bitstream is written and read most-significant-bit first.

use crate::lz::Token;
use crate::EngineError;

const MAX_CODE_LEN: usize = 15;
/// End-of-block symbol. Must be > 256 + MAX_MATCH (= 256 + 258 = 514).
const EOB: u16 = 515;

// ────────────────────────────────────────────────────────────────────────────
// Public API types
// ────────────────────────────────────────────────────────────────────────────

/// A fully built canonical Huffman table.
#[derive(Debug, Clone)]
pub struct HuffmanTable {
    /// Encoding table: `encode[symbol] = (code, code_length_in_bits)`. A symbol
    /// not in the table has length 0.
    pub encode: Vec<(u32, u8)>,
    /// Every symbol in the table as a `(symbol, code_length)` pair, sorted by
    /// `(length, symbol)` so the canonical codes can be reconstructed.
    pub lengths: Vec<(u16, u8)>,
    /// Flat decode table of `(symbol, code_length)`, indexed by the next
    /// `MAX_CODE_LEN` bits of the input (MSB-aligned).
    decode_table: Vec<(u16, u8)>,
}

impl HuffmanTable {
    /// Build a Huffman table from a frequency table.
    /// `freqs[symbol]` = count; symbols with freq=0 are excluded.
    pub fn build(freqs: &[u64]) -> Self {
        let n = freqs.len();

        // Collect non-zero symbols
        let mut symbols: Vec<(u64, u16)> = freqs
            .iter()
            .enumerate()
            .filter(|(_, &f)| f > 0)
            .map(|(i, &f)| (f, i as u16))
            .collect();

        if symbols.is_empty() {
            // Edge case: no data
            return Self::empty(n);
        }

        // Always include EOB
        // (If EOB has freq 0, add it with freq 1)
        if EOB as usize >= n || freqs[EOB as usize] == 0 {
            symbols.push((1, EOB));
        }

        // If only one unique symbol, assign length 1
        let lengths_map: Vec<u8> = if symbols.len() == 1 {
            let sym = symbols[0].1 as usize;
            let mut m = vec![0u8; n.max(sym + 1)];
            m[sym] = 1;
            m
        } else {
            package_merge(&symbols, n.max(EOB as usize + 1), MAX_CODE_LEN)
        };

        Self::from_lengths(&lengths_map)
    }

    /// Build from a length table `lengths_map[symbol] = code_length` (0 = not
    /// present).
    ///
    /// # Panics
    ///
    /// The caller must validate `lengths_map` first — see
    /// [`deserialise_table`] for the rules. An invalid prefix code, a length
    /// above 15 bits or a symbol past the table's alphabet can cause an
    /// out-of-bounds write.
    pub fn from_lengths(lengths_map: &[u8]) -> Self {
        let n = lengths_map.len();
        let mut lengths: Vec<(u16, u8)> = lengths_map
            .iter()
            .enumerate()
            .filter(|(_, &l)| l > 0)
            .map(|(i, &l)| (i as u16, l))
            .collect();

        // Sort by (length, symbol) for canonical assignment
        lengths.sort_by_key(|&(s, l)| (l, s));

        // Assign canonical codes
        let mut encode = vec![(0u32, 0u8); n];
        let mut code: u32 = 0;
        let mut prev_len = 0u8;
        for &(sym, len) in &lengths {
            if prev_len > 0 {
                code = (code + 1) << (len - prev_len);
            }
            encode[sym as usize] = (code, len);
            prev_len = len;
        }

        // Build decode table (up to 2^MAX_CODE_LEN entries)
        let table_size = 1usize << MAX_CODE_LEN;
        let mut decode_table = vec![(u16::MAX, 0u8); table_size];
        for &(sym, len) in &lengths {
            let (c, _) = encode[sym as usize];
            // Fill all entries that share this prefix
            let pad = MAX_CODE_LEN - len as usize;
            let base = (c as usize) << pad;
            for i in 0..(1usize << pad) {
                decode_table[base | i] = (sym, len);
            }
        }

        HuffmanTable {
            encode,
            lengths,
            decode_table,
        }
    }

    fn empty(n: usize) -> Self {
        HuffmanTable {
            encode: vec![(0, 0); n],
            lengths: vec![],
            decode_table: vec![],
        }
    }

    /// Look up the `(code, length_in_bits)` for `sym`.
    ///
    /// # Panics
    ///
    /// Panics if `sym` is outside the table's alphabet.
    pub fn encode_symbol(&self, sym: u16) -> (u32, u8) {
        self.encode[sym as usize]
    }

    /// Decode one symbol from `bits` (MSB-aligned, MAX_CODE_LEN bits available).
    /// Returns `(symbol, code_len)`.
    pub fn decode_symbol(&self, bits: u32) -> Result<(u16, u8), EngineError> {
        let idx = (bits >> (32 - MAX_CODE_LEN)) as usize;
        // A table built by `build` for no symbols has no entries at all.
        match self.decode_table.get(idx) {
            Some(&(sym, len)) if sym != u16::MAX => Ok((sym, len)),
            _ => Err(EngineError::InvalidCode),
        }
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Package-Merge length-limited Huffman
// ────────────────────────────────────────────────────────────────────────────

fn package_merge(symbols: &[(u64, u16)], alphabet: usize, max_len: usize) -> Vec<u8> {
    // Coin-collector / package-merge algorithm (Larmore & Hirschberg)
    // Returns code lengths for all symbols in `alphabet`.

    let mut sorted = symbols.to_vec();
    sorted.sort_by_key(|&(f, _)| f);

    // Start with leaves
    let mut items: Vec<(u64, Vec<u16>)> = sorted.iter().map(|&(f, s)| (f, vec![s])).collect();

    for _ in 0..max_len - 1 {
        // Package pairs
        let mut packages: Vec<(u64, Vec<u16>)> = Vec::new();
        let mut i = 0;
        while i + 1 < items.len() {
            let merged_freq = items[i].0 + items[i + 1].0;
            let mut merged_syms = items[i].1.clone();
            merged_syms.extend_from_slice(&items[i + 1].1);
            packages.push((merged_freq, merged_syms));
            i += 2;
        }
        // Merge packages with original leaves (sorted merge)
        let leaves: Vec<(u64, Vec<u16>)> = sorted.iter().map(|&(f, s)| (f, vec![s])).collect();
        items = merge_sorted(leaves, packages);
    }

    // Take first 2*(n-1) items
    let n = sorted.len();
    let take = (2 * n).saturating_sub(2).min(items.len());
    let mut counts = vec![0u8; alphabet];
    for item in items.into_iter().take(take) {
        for sym in item.1 {
            if (sym as usize) < alphabet {
                counts[sym as usize] += 1;
            }
        }
    }
    counts
}

fn merge_sorted(a: Vec<(u64, Vec<u16>)>, b: Vec<(u64, Vec<u16>)>) -> Vec<(u64, Vec<u16>)> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let mut ai = 0;
    let mut bi = 0;
    while ai < a.len() && bi < b.len() {
        if a[ai].0 <= b[bi].0 {
            out.push(a[ai].clone());
            ai += 1;
        } else {
            out.push(b[bi].clone());
            bi += 1;
        }
    }
    out.extend_from_slice(&a[ai..]);
    out.extend_from_slice(&b[bi..]);
    out
}

// ────────────────────────────────────────────────────────────────────────────
// BitWriter (MSB-first)
// ────────────────────────────────────────────────────────────────────────────

/// Packs bits MSB-first into a byte buffer.
///
/// Caller writes a code plus its length; [`finish`](BitWriter::finish) flushes
/// any trailing bits by zero-padding to the next byte boundary.
pub struct BitWriter {
    buf: Vec<u8>,
    acc: u64,
    bits: u32, // bits in accumulator
}

impl Default for BitWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl BitWriter {
    /// Create an empty bit writer.
    pub fn new() -> Self {
        BitWriter {
            buf: Vec::new(),
            acc: 0,
            bits: 0,
        }
    }

    /// Write `len` bits from `code` (MSB-first, code stored in low bits).
    pub fn write_bits(&mut self, code: u32, len: u8) {
        if len == 0 {
            return;
        }
        self.acc = (self.acc << len) | (code as u64 & ((1u64 << len) - 1));
        self.bits += len as u32;
        while self.bits >= 8 {
            self.bits -= 8;
            self.buf.push((self.acc >> self.bits) as u8);
        }
    }

    /// Flush remaining bits (zero-padded to byte boundary).
    pub fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.buf.push((self.acc << (8 - self.bits)) as u8);
        }
        self.buf
    }
}

// ────────────────────────────────────────────────────────────────────────────
// BitReader (MSB-first)
// ────────────────────────────────────────────────────────────────────────────

/// Reads bits MSB-first from a byte slice, with a 64-bit accumulator kept
/// topped up from the underlying bytes on demand.
pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // byte position
    acc: u64,   // bit accumulator (MSB = next bit to read)
    bits: u32,  // bits available in acc
}

impl<'a> BitReader<'a> {
    /// Create a reader over `data`, starting at the first bit of the first byte.
    pub fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    fn refill(&mut self) {
        while self.bits <= 56 && self.pos < self.data.len() {
            self.acc = (self.acc << 8) | self.data[self.pos] as u64;
            self.pos += 1;
            self.bits += 8;
        }
    }

    /// Return the next up-to-32 bits as a MSB-aligned `u32`, zero-padded on
    /// the right when fewer than 32 bits remain. The bits are not consumed.
    pub fn peek32(&mut self) -> u32 {
        self.refill();
        if self.bits >= 32 {
            (self.acc >> (self.bits - 32)) as u32
        } else {
            (self.acc << (32 - self.bits)) as u32
        }
    }

    /// Consume `n` bits already read with [`peek32`](Self::peek32).
    ///
    /// # Panics
    ///
    /// Panics if `n > 31` because the bit mask is built with a shift.
    pub fn consume(&mut self, n: u8) {
        self.bits = self.bits.saturating_sub(n as u32);
        // Mask off consumed bits
        if self.bits < 64 {
            self.acc &= (1u64 << self.bits) - 1;
        }
    }

    /// How many bits are left to read, in the accumulator and behind it.
    /// In 64 bits: on a 32-bit machine a slice can hold more bits than a
    /// `usize` can count.
    fn bits_left(&self) -> u64 {
        u64::from(self.bits) + (self.data.len() - self.pos) as u64 * 8
    }

    /// Read exactly `n` bits as a u32.
    pub fn read_bits(&mut self, n: u8) -> Result<u32, EngineError> {
        self.refill();
        if self.bits < n as u32 {
            return Err(EngineError::Truncated);
        }
        self.bits -= n as u32;
        let val = (self.acc >> self.bits) as u32;
        self.acc &= (1u64 << self.bits) - 1;
        Ok(val & ((1u32 << n) - 1))
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Serialise / deserialise the Huffman table
// ────────────────────────────────────────────────────────────────────────────

/// Serialise `table` as: u16 LE count, then (u16 LE symbol, u8 len) × count.
pub fn serialise_table(table: &HuffmanTable) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + table.lengths.len() * 3);
    let count = table.lengths.len() as u16;
    out.extend_from_slice(&count.to_le_bytes());
    for &(sym, len) in &table.lengths {
        out.extend_from_slice(&sym.to_le_bytes());
        out.push(len);
    }
    out
}

/// Deserialise a Huffman table from the start of `data`.
/// Returns `(table, bytes_consumed)`.
///
/// The table is checked before anything is built from it:
///
/// - every symbol exists (at most the end-of-block symbol);
/// - every code length is between 1 and 15 bits;
/// - no symbol is listed twice;
/// - the lengths describe a prefix code (Kraft sum not over 1): more codes
///   than their lengths have room for would overflow the decode table;
/// - the end-of-block symbol is there, or a block could never end.
pub fn deserialise_table(data: &[u8]) -> Result<(HuffmanTable, usize), EngineError> {
    let Some(count) = data.get(..2) else {
        return Err(EngineError::Truncated);
    };
    let count = u16::from_le_bytes([count[0], count[1]]) as usize;
    if count == 0 || count > EOB as usize + 1 {
        return Err(EngineError::InvalidTable);
    }
    let needed = 2 + count * 3;
    let Some(entries) = data.get(2..needed) else {
        return Err(EngineError::Truncated);
    };

    let mut lengths_map = vec![0u8; EOB as usize + 1];
    // Each code of length n takes 2^(15 - n) of the 2^15 places there are.
    let mut places_taken: u32 = 0;
    for entry in entries.as_chunks::<3>().0 {
        let sym = u16::from_le_bytes([entry[0], entry[1]]) as usize;
        let len = entry[2];
        if sym > EOB as usize || len == 0 || len as usize > MAX_CODE_LEN {
            return Err(EngineError::InvalidTable);
        }
        if lengths_map[sym] != 0 {
            return Err(EngineError::InvalidTable);
        }
        lengths_map[sym] = len;
        // At most 516 entries of at most 2^14 each: far below u32::MAX.
        places_taken += 1u32 << (MAX_CODE_LEN - len as usize);
    }
    if places_taken > 1u32 << MAX_CODE_LEN || lengths_map[EOB as usize] == 0 {
        return Err(EngineError::InvalidTable);
    }

    Ok((HuffmanTable::from_lengths(&lengths_map), needed))
}

// ────────────────────────────────────────────────────────────────────────────
// Encode / decode token streams
// ────────────────────────────────────────────────────────────────────────────

/// Encode tokens → (HuffmanTable, bitstream bytes).
pub fn encode_tokens(tokens: &[Token]) -> (HuffmanTable, Vec<u8>) {
    // Build frequency table.
    // Symbol space: literals 0..=255, match symbols 256+length (260..=514 for len 4..=258),
    // EOB = 515.  Freqs array size = EOB+1 = 516.
    let mut freqs = vec![0u64; EOB as usize + 1];
    for tok in tokens {
        match tok {
            Token::Literal(b) => freqs[*b as usize] += 1,
            Token::Match { length, .. } => {
                let sym = 256usize + *length as usize;
                // sym is at most 256+258=514 < EOB(515), safe to index directly
                freqs[sym] += 1;
            }
        }
    }
    freqs[EOB as usize] += 1; // EOB always present

    let table = HuffmanTable::build(&freqs);
    let mut bw = BitWriter::new();

    for tok in tokens {
        match tok {
            Token::Literal(b) => {
                let (code, len) = table.encode_symbol(*b as u16);
                bw.write_bits(code, len);
            }
            Token::Match { distance, length } => {
                let sym = (256 + *length as usize) as u16;
                let (code, len) = table.encode_symbol(sym);
                bw.write_bits(code, len);
                // Distance: raw 16-bit (MAX_DIST = 32768 needs 16 bits)
                bw.write_bits(*distance as u32, 16);
            }
        }
    }
    // EOB
    let (code, len) = table.encode_symbol(EOB);
    bw.write_bits(code, len);

    (table, bw.finish())
}

/// Room for this many tokens is taken before the first one is read.
const FIRST_TOKENS: usize = 4096;

/// Decode bitstream → tokens using `table`.
///
/// `max_tokens` is the most tokens the block can hold: every token stands
/// for at least one byte, so it is the length of the block. More than that
/// is an error, not a longer list. The bits must end with the end-of-block
/// code and at most seven bits of padding after it.
pub fn decode_tokens(
    table: &HuffmanTable,
    bitstream: &[u8],
    max_tokens: usize,
) -> Result<Vec<Token>, EngineError> {
    let mut br = BitReader::new(bitstream);
    // A small start, grown as tokens are really read. `max_tokens` comes
    // from the input, and even the number of bits is far more than most
    // streams hold in tokens: neither is a reason to take memory.
    let mut tokens = Vec::with_capacity(max_tokens.min(FIRST_TOKENS));

    loop {
        let bits32 = br.peek32();
        let (sym, len) = table.decode_symbol(bits32)?;
        // `peek32` fills in zeros past the end. A code that needs more bits
        // than are left was read from that filling, not from the input.
        if u64::from(len) > br.bits_left() {
            return Err(EngineError::Truncated);
        }
        br.consume(len);

        if sym == EOB {
            break;
        }
        if tokens.len() >= max_tokens {
            return Err(EngineError::LengthMismatch);
        }
        if sym < 256 {
            tokens.push(Token::Literal(sym as u8));
        } else {
            // Match: sym = 256 + length
            let length = sym - 256;
            let distance = br.read_bits(16)? as u16;
            tokens.push(Token::Match { distance, length });
        }
    }

    // Only the padding of the last byte may follow the end-of-block code.
    if br.bits_left() >= 8 {
        return Err(EngineError::TrailingData);
    }

    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_codes_deterministic() {
        let freqs = vec![10u64, 5, 20, 1, 7, 0, 3];
        let t1 = HuffmanTable::build(&freqs);
        let t2 = HuffmanTable::build(&freqs);
        assert_eq!(t1.lengths, t2.lengths);
    }

    #[test]
    fn encode_decode_round_trip_literals() {
        let tokens: Vec<Token> = b"hello world".iter().map(|&b| Token::Literal(b)).collect();
        let (table, bits) = encode_tokens(&tokens);
        let decoded = decode_tokens(&table, &bits, tokens.len()).unwrap();
        assert_eq!(decoded, tokens);
    }

    #[test]
    fn encode_decode_round_trip_mixed() {
        let tokens = vec![
            Token::Literal(b'a'),
            Token::Literal(b'b'),
            Token::Match {
                distance: 2,
                length: 5,
            },
            Token::Literal(b'c'),
            Token::Match {
                distance: 1,
                length: 10,
            },
        ];
        let (table, bits) = encode_tokens(&tokens);
        let decoded = decode_tokens(&table, &bits, tokens.len()).unwrap();
        assert_eq!(decoded, tokens);
    }

    #[test]
    fn table_serialise_round_trip() {
        let freqs: Vec<u64> = (0..513).map(|i| if i % 3 == 0 { 10 } else { 1 }).collect();
        let table = HuffmanTable::build(&freqs);
        let bytes = serialise_table(&table);
        let (table2, _) = deserialise_table(&bytes).unwrap();
        assert_eq!(table.lengths, table2.lengths);
    }

    #[test]
    fn single_symbol_table() {
        let mut freqs = vec![0u64; 513];
        freqs[42] = 100;
        let table = HuffmanTable::build(&freqs);
        // Symbol 42 and EOB should have length 1
        assert!(table.lengths.iter().any(|&(s, l)| s == 42 && l == 1));
    }
}
