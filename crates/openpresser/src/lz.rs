//! LZ77-style hash chain and token types for PPMO.
//!
//! The hash maps the four bytes at a position to a 16-bit bucket with
//! `v.wrapping_mul(0x9E37_79B9) >> 16`. Each bucket is the head of a chain of
//! prior positions that hashed to it, so finding a candidate copy is a few
//! pointer walks bounded by `max_depth`.
//!
//! Matches run from 4 to 258 bytes and reach at most 32,768 bytes back.

use crate::EngineError;

/// Shortest match emitted as a copy — anything shorter is cheaper as literals.
pub(crate) const MIN_MATCH: usize = 4;
/// Longest match the Huffman symbol space can name.
pub(crate) const MAX_MATCH: usize = 258;
/// Furthest back a copy may reach from its position.
pub(crate) const MAX_DIST: usize = 32768;
const HASH_SIZE: usize = 65536;

/// A single LZ token: either a literal byte, or a back-reference
/// (`distance` bytes earlier, `length` bytes copied).
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// A single uncoded byte.
    Literal(u8),
    /// A copy of `length` bytes from `distance` bytes earlier in the stream.
    Match { distance: u16, length: u16 },
}

/// Hash chain over a slice of bytes, used to find previous positions whose
/// first four bytes match a current position.
///
/// A chain can be emptied with [`reset`](Self::reset) and used for the next
/// piece of data. That costs as much as was put into it, not the whole
/// table, and takes no memory after the first use of that size.
pub(crate) struct HashChain {
    head: Vec<u32>, // head[hash] = most recent position
    next: Vec<u32>, // next[pos]  = previous position with same hash (0 = none)
    /// The buckets of `head` written since the chain was last empty: what
    /// `reset` has to put back. At most one entry for each bucket.
    touched: Vec<u32>,
    max_depth: usize,
}

impl HashChain {
    /// Create an empty chain that will index up to `data_len` positions and
    /// visit at most `max_depth` prior positions per lookup.
    pub(crate) fn new(data_len: usize, max_depth: usize) -> Self {
        HashChain {
            head: vec![u32::MAX; HASH_SIZE],
            next: vec![u32::MAX; data_len.max(1)],
            touched: Vec::with_capacity(HASH_SIZE),
            max_depth,
        }
    }

    /// Make room for data of up to `data_len` positions now, so that no
    /// later [`reset`](Self::reset) for that much or less has to.
    pub(crate) fn reserve(&mut self, data_len: usize) {
        if self.next.len() < data_len {
            self.next.resize(data_len, u32::MAX);
        }
    }

    /// Empty the chain, for a new piece of data of up to `data_len`
    /// positions and lookups of at most `max_depth` steps.
    pub(crate) fn reset(&mut self, data_len: usize, max_depth: usize) {
        for &bucket in &self.touched {
            self.head[bucket as usize] = u32::MAX;
        }
        self.touched.clear();
        // `next` is not cleared: an entry is written when its position is
        // inserted, and only inserted positions are ever followed.
        if self.next.len() < data_len {
            self.next.resize(data_len, u32::MAX);
        }
        self.max_depth = max_depth;
    }

    fn hash4(data: &[u8], pos: usize) -> usize {
        if pos + 4 > data.len() {
            return 0;
        }
        let v = u32::from_le_bytes(data[pos..pos + 4].try_into().expect("4-byte slice"));
        ((v.wrapping_mul(0x9E37_79B9)) >> 16) as usize & (HASH_SIZE - 1)
    }

    /// Insert position `pos` into the chain. `pos` must be less than the
    /// `data_len` passed to [`new`](Self::new).
    pub(crate) fn insert(&mut self, data: &[u8], pos: usize) {
        let h = Self::hash4(data, pos);
        let prev = self.head[h];
        if prev == u32::MAX {
            // First position in this bucket since the chain was empty.
            self.touched.push(h as u32);
        }
        self.next[pos] = prev;
        self.head[h] = pos as u32;
    }

    /// Find the longest match starting at `pos` going **forward**. Returns
    /// `(distance, length)` for a match of at least [`MIN_MATCH`] bytes, or
    /// `None` if nothing qualifies.
    pub(crate) fn find_longest_match_forward(&self, data: &[u8], pos: usize) -> Option<(u16, u16)> {
        if pos + MIN_MATCH > data.len() {
            return None;
        }
        let h = Self::hash4(data, pos);
        let mut best_len = MIN_MATCH - 1;
        let mut best_dist = 0u16;
        let limit = pos.saturating_sub(MAX_DIST);
        let max_len = (data.len() - pos).min(MAX_MATCH);

        let mut cur = self.head[h];
        let mut depth = 0;
        while cur != u32::MAX && depth < self.max_depth {
            let cur_pos = cur as usize;
            if cur_pos < limit {
                break;
            }
            let dist = pos - cur_pos;
            if dist == 0 {
                // `tokenise` inserts `pos` before searching, so the chain head
                // can be `pos` itself; skip it to find an older match.
                cur = self.next[cur_pos];
                depth += 1;
                continue;
            }
            // Count matching bytes
            let mut len = 0;
            while len < max_len && data[pos + len] == data[cur_pos + len] {
                len += 1;
            }
            if len > best_len {
                best_len = len;
                best_dist = dist as u16;
                if best_len == MAX_MATCH {
                    break;
                }
            }
            cur = self.next[cur_pos];
            depth += 1;
        }

        if best_len >= MIN_MATCH {
            Some((best_dist, best_len as u16))
        } else {
            None
        }
    }
}

/// Tokenise `data` using the hash chain.  Returns a Vec of `Token`.
/// Greedy LZ77 (no lazy matching — avoids chain corruption from early insertions).
#[cfg(test)]
pub(crate) fn tokenise(data: &[u8], max_depth: usize) -> Vec<Token> {
    let mut chain = HashChain::new(data.len(), max_depth);
    let mut tokens = Vec::with_capacity(data.len() / 2 + 16);
    tokenise_into(&mut chain, data, max_depth, &mut tokens);
    tokens
}

/// A match this long is taken as it is: the next position is not tried.
const LAZY_LIMIT: u16 = 32;

/// As [`tokenise_into`], but before a match is taken the next position is
/// tried too. If a longer match starts there, the byte here goes out as a
/// literal and the longer match is used (and is itself tried against the
/// position after it). This is "lazy matching", as zlib does it.
pub(crate) fn tokenise_lazy_into(
    chain: &mut HashChain,
    data: &[u8],
    max_depth: usize,
    tokens: &mut Vec<Token>,
) {
    chain.reset(data.len(), max_depth);
    let mut pos = 0;
    // The match found at `pos` on the turn before, when `pos` was the
    // "next position". `pos` is in the chain already then.
    let mut found_ahead: Option<(u16, u16)> = None;

    while pos < data.len() {
        let here = found_ahead.take().or_else(|| {
            chain.insert(data, pos);
            chain.find_longest_match_forward(data, pos)
        });
        let Some((distance, length)) = here else {
            tokens.push(Token::Literal(data[pos]));
            pos += 1;
            continue;
        };

        // How many of the positions the match covers are in the chain.
        let mut inserted = 1;
        if length < LAZY_LIMIT && pos + 1 < data.len() {
            chain.insert(data, pos + 1);
            inserted = 2;
            if let Some((next_distance, next_length)) =
                chain.find_longest_match_forward(data, pos + 1)
            {
                if next_length > length {
                    tokens.push(Token::Literal(data[pos]));
                    pos += 1;
                    found_ahead = Some((next_distance, next_length));
                    continue;
                }
            }
        }
        tokens.push(Token::Match { distance, length });
        // `pos + length <= data.len()`: the search never looks past the end.
        for i in inserted..length as usize {
            chain.insert(data, pos + i);
        }
        pos += length as usize;
    }
}

/// [`tokenise`] with a chain and a token list of the caller's, both used
/// again from block to block. The tokens are added to the end of `tokens`.
pub(crate) fn tokenise_into(
    chain: &mut HashChain,
    data: &[u8],
    max_depth: usize,
    tokens: &mut Vec<Token>,
) {
    chain.reset(data.len(), max_depth);
    let mut pos = 0;

    while pos < data.len() {
        chain.insert(data, pos);

        if let Some((dist, len)) = chain.find_longest_match_forward(data, pos) {
            tokens.push(Token::Match {
                distance: dist,
                length: len,
            });
            // Insert the skipped positions into the chain for future matches.
            // `pos + len <= data.len()` because `len` is bounded by `max_len`
            // in `find_longest_match_forward`, so every `pos + i` is in range.
            for i in 1..len as usize {
                chain.insert(data, pos + i);
            }
            pos += len as usize;
        } else {
            tokens.push(Token::Literal(data[pos]));
            pos += 1;
        }
    }
}

/// Decode a token stream back into bytes: exactly `expected_len` of them.
///
/// A copy must start inside what this call has already produced, and be
/// between [`MIN_MATCH`] and [`MAX_MATCH`] bytes long. The tokens must make
/// `expected_len` bytes, no more and no fewer.
///
/// The tokens are checked in full before any memory is taken for their
/// output. `expected_len` is a number the sender wrote; the tokens are what
/// the sender really sent. Only a stream that is right from its first token
/// to its last gets the room it asks for, and then fills it to the last
/// byte. If that much memory cannot be had, the answer is
/// [`EngineError::LimitExceeded`], not a stopped program.
#[cfg(test)]
pub(crate) fn detokenise(tokens: &[Token], expected_len: usize) -> Result<Vec<u8>, EngineError> {
    check_tokens(tokens, expected_len)?;
    let mut out = Vec::new();
    out.try_reserve_exact(expected_len)
        .map_err(|_| EngineError::LimitExceeded)?;
    write_tokens(tokens, &mut out);
    Ok(out)
}

/// Judges every token without writing a byte: whether these tokens, decoded
/// from an empty start, make exactly `expected_len` bytes, with every copy
/// between [`MIN_MATCH`] and [`MAX_MATCH`] bytes long and starting inside
/// what would exist before it.
///
/// After `Ok`, [`write_tokens`] with the same tokens cannot fail.
pub(crate) fn check_tokens(tokens: &[Token], expected_len: usize) -> Result<(), EngineError> {
    // `made` is how many bytes there would be before each token, which is
    // all a copy needs to be judged by.
    let mut made: usize = 0;
    for tok in tokens {
        let makes = match tok {
            Token::Literal(_) => 1,
            Token::Match { distance, length } => {
                let dist = *distance as usize;
                let len = *length as usize;
                if dist == 0 || dist > made || !(MIN_MATCH..=MAX_MATCH).contains(&len) {
                    return Err(EngineError::InvalidMatch);
                }
                len
            }
        };
        // A sum that does not fit a `usize` is not the expected length
        // either, whatever that is.
        made = made
            .checked_add(makes)
            .filter(|&made| made <= expected_len)
            .ok_or(EngineError::LengthMismatch)?;
    }
    if made != expected_len {
        return Err(EngineError::LengthMismatch);
    }
    Ok(())
}

/// Adds what `tokens` make to the end of `out`. The tokens must have passed
/// [`check_tokens`], and `out` must have the room: nothing is checked here
/// and no memory is asked for.
///
/// A copy reaches back only into what THIS call has added: where `out`
/// stood when the call began is the start of history, so a second part
/// written after a first cannot copy from it.
pub(crate) fn write_tokens(tokens: &[Token], out: &mut Vec<u8>) {
    for tok in tokens {
        match tok {
            Token::Literal(b) => out.push(*b),
            Token::Match { distance, length } => {
                let dist = *distance as usize;
                let start = out.len() - dist;
                for i in 0..*length as usize {
                    let b = out[start + i % dist];
                    out.push(b);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_on_repetitive_input() {
        let data: Vec<u8> = b"abcabcabcabcabc".to_vec();
        let tokens = tokenise(&data, 32);
        // Must have at least one Match token
        assert!(tokens.iter().any(|t| matches!(t, Token::Match { .. })));
        // Round-trip
        let out = detokenise(&tokens, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn min_length_respected() {
        // A pattern of length 3 should not be encoded as a match (MIN_MATCH = 4)
        let data = b"xyzxyzxyz".to_vec();
        let tokens = tokenise(&data, 32);
        for tok in &tokens {
            if let Token::Match { length, .. } = tok {
                assert!(*length >= MIN_MATCH as u16, "match too short: {}", length);
            }
        }
    }

    #[test]
    fn round_trip_all_literals() {
        let data: Vec<u8> = (0..=255u8).collect();
        let tokens = tokenise(&data, 32);
        let out = detokenise(&tokens, data.len()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn round_trip_long_run() {
        let data = vec![0x42u8; 1024];
        let tokens = tokenise(&data, 32);
        let out = detokenise(&tokens, data.len()).unwrap();
        assert_eq!(out, data);
    }

    /// Where taking the first match is not the best: at `a` the four bytes
    /// `abcd` are found, and one byte on, the six bytes `bcdefg`. The lazy
    /// tokeniser lets the `a` go as a literal and takes the six; the plain
    /// one takes the four and has three bytes left over.
    #[test]
    fn lazy_matching_takes_the_longer_match_one_byte_on() {
        let data = b"abcd1234bcdefg5678abcdefg";
        let mut chain = HashChain::new(data.len(), 32);

        let mut plain = Vec::new();
        tokenise_into(&mut chain, data, 32, &mut plain);
        assert_eq!(
            plain[plain.len() - 4..],
            [
                Token::Match {
                    distance: 18,
                    length: 4
                },
                Token::Literal(b'e'),
                Token::Literal(b'f'),
                Token::Literal(b'g'),
            ]
        );

        let mut lazy = Vec::new();
        tokenise_lazy_into(&mut chain, data, 32, &mut lazy);
        assert_eq!(
            lazy[lazy.len() - 2..],
            [
                Token::Literal(b'a'),
                Token::Match {
                    distance: 11,
                    length: 6
                },
            ]
        );
        assert_eq!(detokenise(&lazy, data.len()).unwrap(), data);
        assert_eq!(lazy.len() + 2, plain.len());
    }
}
