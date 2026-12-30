//! Format version 1 only: PPMO's "middle-out" split. Pick a pivot inside a
//! block and tokenise the two parts independently. Version 2 codes a block
//! as one stream and does not use this module.
//!
//! 1. [`find_pivot_with`] scans the block at a stride of 64 bytes and scores each
//!    candidate by how much LZ matching a window of up to 512 bytes around it
//!    yields. The highest-scoring candidate wins; the midpoint is the
//!    fallback for blocks too small to score.
//!
//! 2. [`encode_parts`] tokenises `block[..pivot]` and `block[pivot..]`
//!    separately, each from its own start with an empty hash chain. The two
//!    parts share no LZ history — a copy in one cannot reach into the other.
//!
//! The left token count is written into the block header so the decoder can
//! split the combined token stream without byte counting.

use crate::lz::{check_tokens, tokenise_into, write_tokens, HashChain, Token, MIN_MATCH};
use crate::EngineError;

const STRIDE: usize = 64;
const WINDOW: usize = 512;
const SCORE_DEPTH: usize = 8;

/// Find the pivot position in `block` using a density scan. The chain is
/// the caller's, emptied and used again for every window instead of made
/// new each time.
pub(crate) fn find_pivot_with(chain: &mut HashChain, block: &[u8]) -> usize {
    let b = block.len();
    if b <= MIN_MATCH * 2 {
        return b / 2;
    }

    let mut best_score = 0u64;
    let mut best_pivot = b / 2;

    let mut candidate = 0usize;
    while candidate < b {
        let win_start = candidate.saturating_sub(WINDOW / 2);
        let win_end = (candidate + WINDOW / 2).min(b);
        let window = &block[win_start..win_end];

        let score = score_window(chain, window);

        if score > best_score {
            best_score = score;
            best_pivot = candidate;
        }

        candidate += STRIDE;
    }

    // Clamp pivot so both passes have at least `MIN_MATCH` bytes to work with.
    // The early return above guarantees `b > MIN_MATCH * 2`, so `MIN_MATCH <
    // b - MIN_MATCH`.
    best_pivot.clamp(MIN_MATCH, b - MIN_MATCH)
}

fn score_window(chain: &mut HashChain, window: &[u8]) -> u64 {
    chain.reset(window.len(), SCORE_DEPTH);
    let mut score = 0u64;
    let mut pos = 0;
    while pos < window.len() {
        chain.insert(window, pos);
        if let Some((_d, l)) = chain.find_longest_match_forward(window, pos) {
            score += l as u64;
            pos += l as usize;
        } else {
            pos += 1;
        }
    }
    score
}

/// The two parts of `block` as one list: the tokens of `block[..pivot]`,
/// then those of `block[pivot..]`, added to the end of `tokens`. Returns
/// `(pivot, number of tokens in the left part)`.
///
/// The chain and the list are the caller's, used again from block to block.
pub(crate) fn encode_parts(
    chain: &mut HashChain,
    block: &[u8],
    max_depth: usize,
    tokens: &mut Vec<Token>,
) -> (usize, usize) {
    let before = tokens.len();
    let pivot = find_pivot_with(chain, block);
    tokenise_into(chain, &block[..pivot], max_depth, tokens);
    let left_count = tokens.len() - before;
    tokenise_into(chain, &block[pivot..], max_depth, tokens);
    (pivot, left_count)
}

/// Decode the two parts back into the original block, in a buffer of the
/// caller's, which is emptied first and holds exactly the block afterwards.
///
/// The left tokens must make exactly `pivot` bytes and the right tokens the
/// rest. Each part is decoded on its own: a copy in the right part cannot
/// reach into the left part.
///
/// Both parts are judged in full before a byte of room is asked for, and
/// the room is asked for in the way that can say no.
pub(crate) fn decode_parts(
    pivot: usize,
    left_tokens: &[Token],
    right_tokens: &[Token],
    original_len: usize,
    out: &mut Vec<u8>,
) -> Result<(), EngineError> {
    out.clear();
    let Some(right_len) = original_len.checked_sub(pivot) else {
        return Err(EngineError::LengthMismatch);
    };
    check_tokens(left_tokens, pivot)?;
    check_tokens(right_tokens, right_len)?;
    out.try_reserve_exact(original_len)
        .map_err(|_| EngineError::LimitExceeded)?;
    write_tokens(left_tokens, out);
    // The right part starts its own history where the left part ends.
    write_tokens(right_tokens, out);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_pivot(block: &[u8]) -> usize {
        find_pivot_with(&mut HashChain::new(WINDOW, SCORE_DEPTH), block)
    }

    /// The two parts of `block` coded and decoded again.
    fn there_and_back(block: &[u8]) -> Vec<u8> {
        let mut chain = HashChain::new(0, 32);
        let mut tokens = Vec::new();
        let (pivot, left_count) = encode_parts(&mut chain, block, 32, &mut tokens);
        let (left, right) = tokens.split_at(left_count);
        let mut out = vec![0xEE; 3]; // not empty: `decode_parts` empties it
        decode_parts(pivot, left, right, block.len(), &mut out).unwrap();
        out
    }

    #[test]
    fn pivot_uniform_block() {
        let block = vec![0u8; 512];
        let p = find_pivot(&block);
        let center = block.len() / 2;
        let tolerance = block.len() / 4;
        assert!(
            p >= center.saturating_sub(tolerance) && p <= center + tolerance,
            "pivot={} out of range for uniform block",
            p
        );
    }

    #[test]
    fn round_trip_small() {
        let block = b"hello world hello world!!".to_vec();
        let recovered = there_and_back(&block);
        assert_eq!(recovered, block);
    }

    #[test]
    fn round_trip_large() {
        let text = b"The quick brown fox jumps over the lazy dog. ";
        let mut block = Vec::with_capacity(131072);
        while block.len() < 131072 {
            block.extend_from_slice(text);
        }
        block.truncate(131072);
        let recovered = there_and_back(&block);
        assert_eq!(recovered, block);
    }

    #[test]
    fn round_trip_zeros() {
        let block = vec![0u8; 65536];
        let recovered = there_and_back(&block);
        assert_eq!(recovered, block);
    }

    #[test]
    fn round_trip_random_like() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut block = Vec::with_capacity(4096);
        for i in 0u64..4096 {
            let mut h = DefaultHasher::new();
            i.hash(&mut h);
            block.push(h.finish() as u8);
        }
        let recovered = there_and_back(&block);
        assert_eq!(recovered, block);
    }
}
