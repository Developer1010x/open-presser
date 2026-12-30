//! Canonical, length-limited Huffman coding for PPMO blocks.
//!
//! The tables, the choice of code lengths and the bit I/O here serve both
//! format versions. The token coding below is that of format version 1: one
//! table covers literals, match lengths and the end-of-block code, and
//! distances are written raw (not Huffman-coded). Version 2 codes lengths
//! and distances in slots, with a second table (the crate-private `v2`
//! module).
//!
//! Symbol space of version 1:
//! * `0..=255` — literal byte.
//! * `260..=514` — match of length `symbol - 256` (so lengths `MIN_MATCH..=MAX_MATCH`,
//!   i.e. 4..=258). Followed in the bitstream by a raw 16-bit distance, written
//!   most-significant bit first like every other field (bit 15 of the distance
//!   first, bit 0 last — not little-endian byte order).
//! * `515` — end-of-block (`EOB`), chosen so it sits one above every match symbol.
//!
//! Code lengths are clamped to 15 bits by the Package-Merge algorithm, and the
//! bitstream is written and read most-significant-bit first.

mod bitio;

use crate::lz::Token;
use crate::EngineError;
pub(crate) use bitio::BitReader;
pub use bitio::BitWriter;

pub(crate) const MAX_CODE_LEN: usize = 15;
/// How many bits index the first level of a decode table. Codes this short
/// are found in one step; a block's common symbols have short codes.
const ROOT_BITS: usize = 10;
/// Marks a first-level entry that points to a second-level table.
const LINK: u8 = 0x80;
/// "No code has this pattern."
const NO_CODE: (u16, u8) = (u16::MAX, 0);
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
    pub(crate) encode: Vec<(u32, u8)>,
    /// Every symbol in the table as a `(symbol, code_length)` pair, sorted by
    /// `(length, symbol)` so the canonical codes can be reconstructed.
    pub(crate) lengths: Vec<(u16, u8)>,
    /// The table for reading codes, in two levels.
    ///
    /// The first `2^ROOT_BITS` entries are indexed by the next `ROOT_BITS`
    /// bits of the input. For a code of up to `ROOT_BITS` bits the entry is
    /// `(symbol, code length)`. Longer codes that start with those bits
    /// share a second table further on in the list: the entry is then
    /// `(where it starts, LINK | how many more bits index it)`, and its
    /// entries are `(symbol, code length)` again. `(u16::MAX, 0)` is a
    /// pattern no code has.
    decode_table: Vec<(u16, u8)>,
}

impl HuffmanTable {
    /// Build a Huffman table from a frequency table.
    /// `freqs[symbol]` = count; symbols with freq=0 are excluded.
    pub(crate) fn build(freqs: &[u64]) -> Self {
        let mut lengths_map = Vec::new();
        let mut table = Self::empty(freqs.len());
        if choose_lengths(freqs, &mut LengthScratch::new(), &mut lengths_map) {
            table.rebuild(&lengths_map, true);
        }
        table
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
        let mut table = Self::empty(0);
        table.rebuild(lengths_map, true);
        table
    }

    /// Make this table over again from `lengths_map`, in the memory it
    /// already has. `decode` says whether the table for reading codes is
    /// built too; a table used only to write codes does without.
    ///
    /// # Panics
    ///
    /// As [`from_lengths`](Self::from_lengths).
    pub(crate) fn rebuild(&mut self, lengths_map: &[u8], decode: bool) {
        let n = lengths_map.len();
        self.lengths.clear();
        // Room for every symbol at once: a later table with more symbols in
        // use than this one must not have to ask for more.
        self.lengths.reserve(n);
        self.lengths.extend(
            lengths_map
                .iter()
                .enumerate()
                .filter(|(_, &l)| l > 0)
                .map(|(i, &l)| (i as u16, l)),
        );

        // Sort by (length, symbol) for canonical assignment. No two entries
        // have the same key, so the order is the same as a stable sort's,
        // without the memory a stable sort takes.
        self.lengths.sort_unstable_by_key(|&(s, l)| (l, s));

        // Assign canonical codes
        self.encode.clear();
        self.encode.resize(n, (0u32, 0u8));
        let mut code: u32 = 0;
        let mut prev_len = 0u8;
        for &(sym, len) in &self.lengths {
            if prev_len > 0 {
                code = (code + 1) << (len - prev_len);
            }
            self.encode[sym as usize] = (code, len);
            prev_len = len;
        }

        self.decode_table.clear();
        if !decode {
            return;
        }
        // Room for the largest table this alphabet can need, taken once:
        // the first level, and a second-level table of the largest size for
        // every first-level entry that could have one (no more of those
        // than there are symbols).
        let root = 1usize << ROOT_BITS;
        let largest_second = 1usize << (MAX_CODE_LEN - ROOT_BITS);
        self.decode_table
            .reserve(root + n.min(root) * largest_second);
        self.decode_table.resize(root, NO_CODE);

        // `lengths` is in order of code length, and codes are handed out in
        // that order, counting up. So the codes that share their first
        // `ROOT_BITS` bits stand next to each other.
        let mut at = 0;
        while at < self.lengths.len() {
            let (sym, len) = self.lengths[at];
            let (code, _) = self.encode[sym as usize];
            let len = len as usize;
            if len <= ROOT_BITS {
                // Every first-level entry that starts with this code.
                let pad = ROOT_BITS - len;
                let base = (code as usize) << pad;
                self.decode_table[base..base + (1 << pad)].fill((sym, len as u8));
                at += 1;
                continue;
            }

            // A run of longer codes with the same first bits: one
            // second-level table, indexed by as many bits as the longest of
            // them has left.
            let first_bits = (code as usize) >> (len - ROOT_BITS);
            let mut end = at;
            let mut more_bits = 0;
            while let Some(&(sym, len)) = self.lengths.get(end) {
                let (code, _) = self.encode[sym as usize];
                let len = len as usize;
                if (code as usize) >> (len - ROOT_BITS) != first_bits {
                    break;
                }
                more_bits = more_bits.max(len - ROOT_BITS);
                end += 1;
            }
            let start = self.decode_table.len();
            self.decode_table
                .resize(start + (1usize << more_bits), NO_CODE);
            self.decode_table[first_bits] = (start as u16, LINK | more_bits as u8);
            for &(sym, len) in &self.lengths[at..end] {
                let (code, _) = self.encode[sym as usize];
                let rest = len as usize - ROOT_BITS;
                let pad = more_bits - rest;
                let base = start + (((code as usize) & ((1 << rest) - 1)) << pad);
                self.decode_table[base..base + (1 << pad)].fill((sym, len));
            }
            at = end;
        }
    }

    pub(crate) fn empty(n: usize) -> Self {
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
    pub(crate) fn decode_symbol(&self, bits: u32) -> Result<(u16, u8), EngineError> {
        // A table built by `build` for no symbols has no entries at all.
        let first = (bits >> (32 - ROOT_BITS)) as usize;
        let Some(&(value, len)) = self.decode_table.get(first) else {
            return Err(EngineError::InvalidCode);
        };
        let (symbol, len) = if len & LINK == 0 {
            (value, len)
        } else {
            let more_bits = (len & !LINK) as usize;
            let rest = (bits >> (32 - ROOT_BITS - more_bits)) as usize & ((1 << more_bits) - 1);
            self.decode_table[value as usize + rest]
        };
        if len == 0 {
            return Err(EngineError::InvalidCode);
        }
        Ok((symbol, len))
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Package-Merge length-limited Huffman
// ────────────────────────────────────────────────────────────────────────────

/// Working memory for [`choose_lengths`], kept from one block to the next.
pub(crate) struct LengthScratch {
    /// The symbols in use as `(count, order they were listed in, symbol)`,
    /// sorted by count and then by that order.
    leaves: Vec<(u64, u32, u16)>,
    /// The counts of the items of the level before, and of this level.
    prev: Vec<u64>,
    cur: Vec<u64>,
    /// For every level, for every item in its order: is it a package (two
    /// items of the level before taken together) and not a single symbol.
    packages: Vec<Vec<bool>>,
}

impl LengthScratch {
    /// Room for the 516 symbols a block can use, taken once.
    pub(crate) fn new() -> Self {
        let symbols = EOB as usize + 1;
        Self {
            leaves: Vec::with_capacity(symbols),
            prev: Vec::with_capacity(2 * symbols),
            cur: Vec::with_capacity(2 * symbols),
            packages: (0..MAX_CODE_LEN)
                .map(|_| Vec::with_capacity(2 * symbols))
                .collect(),
        }
    }
}

/// Chooses a code length of at most 15 bits for every symbol with a count
/// above zero, by package-merge (Larmore and Hirschberg), and writes them
/// to `lengths_map[symbol]`. The end-of-block symbol always gets a code.
///
/// Returns `false`, with nothing chosen, when no symbol has a count.
///
/// How it works. Level 1 is the symbols, sorted by count. Each further
/// level is the symbols again, merged in order with "packages": the items
/// of the level before taken two and two, each pair's counts added. The
/// first `2n - 2` items of the last level are taken; a package among them
/// takes its two items of the level before; and so on down. A symbol's code
/// length is the number of levels at which it was taken.
///
/// The symbols stand in the same order at every level, and the items taken
/// at a level are always the first so-many. So what is taken at a level is
/// "the first `a` symbols and the first `p` packages", and no package needs
/// to remember what is in it. That is what lets this work in memory of a
/// fixed size.
///
/// Equal counts are ordered by the order the symbols were listed in, and at
/// a merge a symbol goes before a package of the same count. The lengths,
/// and so the bytes of every archive, depend on both rules.
pub(crate) fn choose_lengths(
    freqs: &[u64],
    scratch: &mut LengthScratch,
    lengths_map: &mut Vec<u8>,
) -> bool {
    choose_lengths_with(freqs, Some(EOB), scratch, lengths_map)
}

/// [`choose_lengths`] for any alphabet. `always` is a symbol that gets a
/// code even when it has no count (version 1's end-of-block symbol), and
/// the table is made long enough to hold it. With `None` only the symbols
/// with a count get one, and the table is as long as `freqs`.
pub(crate) fn choose_lengths_with(
    freqs: &[u64],
    always: Option<u16>,
    scratch: &mut LengthScratch,
    lengths_map: &mut Vec<u8>,
) -> bool {
    let n = freqs.len();
    let LengthScratch {
        leaves,
        prev,
        cur,
        packages,
    } = scratch;

    leaves.clear();
    for (symbol, &count) in freqs.iter().enumerate() {
        if count > 0 {
            leaves.push((count, leaves.len() as u32, symbol as u16));
        }
    }
    lengths_map.clear();
    if leaves.is_empty() {
        lengths_map.resize(n, 0);
        return false;
    }
    // Always include the symbol asked for (if it has no count, with a count
    // of 1).
    let alphabet = match always {
        Some(symbol) => {
            if symbol as usize >= n || freqs[symbol as usize] == 0 {
                leaves.push((1, leaves.len() as u32, symbol));
            }
            n.max(symbol as usize + 1)
        }
        None => n,
    };

    // If only one unique symbol, assign length 1
    if leaves.len() == 1 {
        let symbol = leaves[0].2 as usize;
        lengths_map.resize(n.max(symbol + 1), 0);
        lengths_map[symbol] = 1;
        return true;
    }
    lengths_map.resize(alphabet, 0);

    // By count, then by the order listed: no two keys are equal, so this is
    // the order a stable sort by count would give.
    leaves.sort_unstable();
    let symbols = leaves.len();

    // Level 1: the symbols alone.
    cur.clear();
    cur.extend(leaves.iter().map(|leaf| leaf.0));
    packages[0].clear();
    packages[0].resize(symbols, false);

    for level in packages.iter_mut().skip(1) {
        std::mem::swap(prev, cur);
        cur.clear();
        level.clear();
        let pairs = prev.len() / 2;
        let (mut leaf, mut pair) = (0, 0);
        while leaf < symbols || pair < pairs {
            let package = pair < pairs && {
                let count = prev[2 * pair] + prev[2 * pair + 1];
                // A symbol goes first when the counts are equal.
                leaf == symbols || leaves[leaf].0 > count
            };
            if package {
                cur.push(prev[2 * pair] + prev[2 * pair + 1]);
                pair += 1;
            } else {
                cur.push(leaves[leaf].0);
                leaf += 1;
            }
            level.push(package);
        }
    }

    // Down from the last level: how many of its first items are taken, how
    // many of those are symbols, and so how many items the packages among
    // them take from the level before.
    let mut taken = (2 * symbols - 2).min(packages[MAX_CODE_LEN - 1].len());
    for level in packages.iter().rev() {
        let taken_symbols = level[..taken].iter().filter(|&&package| !package).count();
        for leaf in &leaves[..taken_symbols] {
            if let Some(length) = lengths_map.get_mut(leaf.2 as usize) {
                *length += 1;
            }
        }
        taken = 2 * (taken - taken_symbols);
    }
    true
}

/// The first form of the function above, kept to check the new one against:
/// it carries in every package the list of the symbols in it.
#[cfg(test)]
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

#[cfg(test)]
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
    let mut table = HuffmanTable::empty(0);
    let used = read_table_into(data, &mut Vec::new(), &mut table)?;
    Ok((table, used))
}

/// [`deserialise_table`] into a table and a list of lengths of the
/// caller's, both used again from block to block. Returns the bytes read.
/// After an error `table` is not to be used.
pub(crate) fn read_table_into(
    data: &[u8],
    lengths_map: &mut Vec<u8>,
    table: &mut HuffmanTable,
) -> Result<usize, EngineError> {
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

    lengths_map.clear();
    lengths_map.resize(EOB as usize + 1, 0);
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

    table.rebuild(lengths_map, true);
    Ok(needed)
}

// ────────────────────────────────────────────────────────────────────────────
// Encode / decode token streams
// ────────────────────────────────────────────────────────────────────────────

/// How often each symbol occurs in `tokens`, the end-of-block symbol
/// included, written over `freqs`.
fn count_symbols(tokens: &[Token], freqs: &mut Vec<u64>) {
    // Symbol space: literals 0..=255, match symbols 256+length (260..=514 for len 4..=258),
    // EOB = 515.  Freqs array size = EOB+1 = 516.
    freqs.clear();
    freqs.resize(EOB as usize + 1, 0);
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
}

/// The codes of `tokens` and of the end of the block, written with `table`.
fn write_token_bits(table: &HuffmanTable, tokens: &[Token], bw: &mut BitWriter) {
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
                // Distance: raw 16 bits, MSB first (MAX_DIST = 32768 needs 16 bits).
                bw.write_bits(*distance as u32, 16);
            }
        }
    }
    // EOB
    let (code, len) = table.encode_symbol(EOB);
    bw.write_bits(code, len);
}

/// Encode tokens → (HuffmanTable, bitstream bytes).
pub fn encode_tokens(tokens: &[Token]) -> (HuffmanTable, Vec<u8>) {
    let mut freqs = Vec::new();
    count_symbols(tokens, &mut freqs);
    let table = HuffmanTable::build(&freqs);
    let mut bw = BitWriter::new();
    write_token_bits(&table, tokens, &mut bw);
    (table, bw.finish())
}

/// Writes tokens as a code table followed by their bits, with working
/// memory that is taken once and used for every block after.
pub(crate) struct TokenCoder {
    freqs: Vec<u64>,
    lengths_map: Vec<u8>,
    scratch: LengthScratch,
    table: HuffmanTable,
}

impl TokenCoder {
    pub(crate) fn new() -> Self {
        let symbols = EOB as usize + 1;
        let mut table = HuffmanTable::empty(symbols);
        table.lengths.reserve(symbols);
        Self {
            freqs: Vec::with_capacity(symbols),
            lengths_map: Vec::with_capacity(symbols),
            scratch: LengthScratch::new(),
            table,
        }
    }

    /// The most bytes [`encode_into`](Self::encode_into) can add for
    /// `tokens` tokens: the largest table, 31 bits for each token (a code of
    /// 15 bits and a distance of 16), and the end code.
    pub(crate) fn largest_output(tokens: usize) -> usize {
        2 + (EOB as usize + 1) * 3 + tokens.saturating_mul(4).saturating_add(2)
    }

    /// Adds to the end of `out` what [`serialise_table`] and
    /// [`encode_tokens`] would give for `tokens`, one after the other.
    pub(crate) fn encode_into(&mut self, tokens: &[Token], out: &mut Vec<u8>) {
        count_symbols(tokens, &mut self.freqs);
        // The end-of-block symbol was counted, so there is always a symbol.
        choose_lengths(&self.freqs, &mut self.scratch, &mut self.lengths_map);
        self.table.rebuild(&self.lengths_map, false);

        out.extend_from_slice(&(self.table.lengths.len() as u16).to_le_bytes());
        for &(sym, len) in &self.table.lengths {
            out.extend_from_slice(&sym.to_le_bytes());
            out.push(len);
        }
        let mut bw = BitWriter::appending_to(std::mem::take(out));
        write_token_bits(&self.table, tokens, &mut bw);
        *out = bw.finish();
    }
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
    let mut tokens = Vec::new();
    decode_tokens_into(table, bitstream, max_tokens, &mut tokens)?;
    Ok(tokens)
}

/// [`decode_tokens`] into a list of the caller's, emptied first and used
/// again from block to block.
pub(crate) fn decode_tokens_into(
    table: &HuffmanTable,
    bitstream: &[u8],
    max_tokens: usize,
    tokens: &mut Vec<Token>,
) -> Result<(), EngineError> {
    let mut br = BitReader::new(bitstream);
    tokens.clear();
    // A small start, grown as tokens are really read. `max_tokens` comes
    // from the input, and even the number of bits is far more than most
    // streams hold in tokens: neither is a reason to take memory.
    tokens.reserve(max_tokens.min(FIRST_TOKENS));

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
        // Grow fallibly: `max_tokens` can be as large as `usize::MAX` when a
        // caller sets no limits, and a hostile stream must not push the
        // process into an aborting allocation.
        tokens
            .try_reserve(1)
            .map_err(|_| EngineError::LimitExceeded)?;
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

    Ok(())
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

    /// What `HuffmanTable::build` did before `choose_lengths` existed: the
    /// first package-merge, with its lists of symbols.
    fn first_lengths(freqs: &[u64]) -> Option<Vec<u8>> {
        let n = freqs.len();
        let mut symbols: Vec<(u64, u16)> = freqs
            .iter()
            .enumerate()
            .filter(|(_, &f)| f > 0)
            .map(|(i, &f)| (f, i as u16))
            .collect();
        if symbols.is_empty() {
            return None;
        }
        if EOB as usize >= n || freqs[EOB as usize] == 0 {
            symbols.push((1, EOB));
        }
        Some(if symbols.len() == 1 {
            let sym = symbols[0].1 as usize;
            let mut m = vec![0u8; n.max(sym + 1)];
            m[sym] = 1;
            m
        } else {
            package_merge(&symbols, n.max(EOB as usize + 1), MAX_CODE_LEN)
        })
    }

    /// The code lengths decide the bytes of every archive. The chooser that
    /// works in fixed memory must pick exactly what the first one picked,
    /// for every table of counts: few symbols and many, equal counts (where
    /// the order of ties decides), counts that grow so fast that the 15-bit
    /// limit binds, alphabets shorter and longer than a block's, and with
    /// the same working memory used again from one table to the next.
    #[test]
    fn the_chooser_in_fixed_memory_picks_what_the_first_one_picked() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut scratch = LengthScratch::new();
        let mut chosen = Vec::new();
        let mut limit_reached = 0;

        for case in 0..4000u32 {
            let n = match case % 8 {
                0 => 2,
                1 => 40,
                2 => 513,
                3 => 700,
                _ => EOB as usize + 1,
            };
            let used = 1 + (next() as usize % n.min(1 + (case as usize % 520)));
            let mut freqs = vec![0u64; n];
            for i in 0..used {
                let at = next() as usize % n;
                freqs[at] = match case % 7 {
                    0 => 1,                    // all equal
                    1 => 1 + next() % 3,       // many ties
                    2 => 1 + next() % 100_000, // spread out
                    3 => 1u64 << (i % 40),     // doubling: the limit binds
                    4 => [1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144][i % 12] << (i / 12 % 30),
                    5 => 1 + (next() % 2) * 1_000_000,
                    _ => 1 + next() % 17,
                };
            }
            if case % 5 == 0 {
                freqs.fill(0);
                if case % 10 == 0 && n > 3 {
                    freqs[next() as usize % n] = 9;
                }
            }

            let first = first_lengths(&freqs);
            let any = choose_lengths(&freqs, &mut scratch, &mut chosen);
            assert_eq!(any, first.is_some(), "case {case}");
            if let Some(first) = first {
                assert_eq!(chosen, first, "case {case}: the lengths differ");
                if first.iter().any(|&l| l as usize == MAX_CODE_LEN) {
                    limit_reached += 1;
                }
                // And what was chosen is a code: Kraft sum not over 1.
                let places: u64 = first
                    .iter()
                    .filter(|&&l| l > 0)
                    .map(|&l| 1u64 << (MAX_CODE_LEN - l as usize))
                    .sum();
                assert!(places <= 1 << MAX_CODE_LEN, "case {case}");
            }
        }
        assert!(
            limit_reached > 100,
            "the 15-bit limit was reached {limit_reached} times only"
        );
    }

    #[test]
    fn single_symbol_table() {
        let mut freqs = vec![0u64; 513];
        freqs[42] = 100;
        let table = HuffmanTable::build(&freqs);
        // Symbol 42 and EOB should have length 1
        assert!(table.lengths.iter().any(|&(s, l)| s == 42 && l == 1));
    }

    /// The two-level table against the plainest way to read a code: try
    /// every code of the table against the bits. For tables of many shapes
    /// (full, with room left, one code, long codes only) and for every
    /// pattern of 15 bits.
    #[test]
    fn the_two_level_table_reads_what_the_codes_say() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..40 {
            // Code lengths picked at random while there is room for them.
            let symbols = 1 + (next() % 516) as usize;
            let shortest = 1 + (next() % 12) as u32;
            let mut lengths_map = vec![0u8; symbols];
            let mut room: u32 = 1 << MAX_CODE_LEN;
            for length in lengths_map.iter_mut() {
                let wanted = shortest + (next() % (16 - shortest) as u64) as u32;
                let cost = 1u32 << (MAX_CODE_LEN as u32 - wanted);
                // Some cases stop early and leave patterns without a code.
                if cost <= room && next() % 16 != 0 {
                    *length = wanted as u8;
                    room -= cost;
                }
            }
            if lengths_map.iter().all(|&length| length == 0) {
                lengths_map[0] = 15;
            }
            let table = HuffmanTable::from_lengths(&lengths_map);

            for pattern in 0..1u32 << MAX_CODE_LEN {
                let bits = pattern << (32 - MAX_CODE_LEN);
                let plain = table.lengths.iter().find_map(|&(symbol, length)| {
                    let (code, _) = table.encode_symbol(symbol);
                    (bits >> (32 - u32::from(length)) == code).then_some((symbol, length))
                });
                assert_eq!(
                    table.decode_symbol(bits).ok(),
                    plain,
                    "case {case}, pattern {pattern:015b}"
                );
            }
        }
    }
}
