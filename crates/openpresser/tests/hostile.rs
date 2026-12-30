//! Archives and blocks that are wrong on purpose.
//!
//! Each test starts from something valid and changes one thing. The decoder
//! must answer every one of them with an error: no panic, no endless loop,
//! no memory taken on the word of the input, and no wrong bytes handed back
//! as if they were right.
//!
//! The header checksum is recomputed after a header change, so the change
//! gets past that check and reaches the code behind it.

use openpresser::block::decompress_block;
use openpresser::format::{crc32, write_header, BlockEntry, PpmoHeader, HEADER_BASE_LEN};
use openpresser::huffman::{encode_tokens, serialise_table};
use openpresser::lz::Token;
use openpresser::{compress_v1, decompress, inspect, verify, CompressOptions};

fn refused<T>(result: Result<T, openpresser::EngineError>) {
    assert!(result.is_err(), "hostile input was accepted");
}

/// An archive of format version 1: the tests here are about the reader of
/// that version, which every build keeps. `tests/v2.rs` has the same for
/// version 2.
fn archive_of(data: &[u8]) -> Vec<u8> {
    let opts = CompressOptions {
        parallel: false,
        ..Default::default()
    };
    compress_v1(data, &opts).unwrap()
}

/// Some text that compresses, as one block.
fn sample() -> Vec<u8> {
    b"the cat and the dog and the cat and the bird. ".repeat(40)
}

/// Changes header bytes 0..22 and makes the header checksum fit again.
fn change_header(archive: &mut [u8], change: impl FnOnce(&mut [u8])) {
    change(&mut archive[..22]);
    let sum = crc32(&archive[..22]);
    archive[22..26].copy_from_slice(&sum.to_le_bytes());
}

fn lit(byte: u8) -> Token {
    Token::Literal(byte)
}

fn copy(distance: u16, length: u16) -> Token {
    Token::Match { distance, length }
}

/// One block in its stored form, from tokens of our choosing.
fn block_of(pivot: u32, left_count: u32, tokens: &[Token]) -> Vec<u8> {
    let (table, bits) = encode_tokens(tokens);
    let mut out = Vec::new();
    out.extend_from_slice(&pivot.to_le_bytes());
    out.extend_from_slice(&left_count.to_le_bytes());
    out.extend_from_slice(&serialise_table(&table));
    out.extend_from_slice(&bits);
    out
}

/// One block with a table written by hand: `(symbol, code length)` pairs.
fn block_with_table(table: &[(u16, u8)], bits: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(table.len() as u16).to_le_bytes());
    for &(symbol, length) in table {
        out.extend_from_slice(&symbol.to_le_bytes());
        out.push(length);
    }
    out.extend_from_slice(bits);
    out
}

/// The valid stored form of `plain` as one block.
fn valid_block(plain: &[u8]) -> Vec<u8> {
    let archive = archive_of(plain);
    archive[HEADER_BASE_LEN + 12..].to_vec()
}

/// Where the table of a stored block is: `(number of entries, offset of the
/// first entry)`.
fn table_of(block: &[u8]) -> (usize, usize) {
    (u16::from_le_bytes([block[8], block[9]]) as usize, 10)
}

// ── The archive header and the block directory ──────────────────────────────

/// Card B10, case 1: the header says how much memory to take.
#[test]
fn a_header_that_claims_a_huge_size_takes_no_memory() {
    let mut archive = archive_of(&sample());
    change_header(&mut archive, |header| {
        header[10..18].copy_from_slice(&(1u64 << 62).to_le_bytes());
    });
    refused(decompress(&archive));
    refused(verify(&archive));
}

/// Case 7: a block size of zero.
#[test]
fn a_block_size_of_zero_is_refused() {
    let mut archive = archive_of(&sample());
    change_header(&mut archive, |header| {
        header[18..22].copy_from_slice(&0u32.to_le_bytes());
    });
    refused(decompress(&archive));
    refused(verify(&archive));
    refused(inspect(&archive));
}

/// Case 7: a block that is longer than the block size the header gives.
#[test]
fn a_block_longer_than_the_block_size_is_refused() {
    let mut archive = archive_of(&sample());
    change_header(&mut archive, |header| {
        header[18..22].copy_from_slice(&10u32.to_le_bytes());
    });
    refused(decompress(&archive));
    refused(verify(&archive));
}

/// Case 7: the lengths in the directory must add up to the size in the
/// header.
#[test]
fn a_directory_that_does_not_add_up_is_refused() {
    let plain = sample();
    let mut archive = archive_of(&plain);
    let entry = HEADER_BASE_LEN;
    let more = plain.len() as u32 + 7;
    archive[entry + 4..entry + 8].copy_from_slice(&more.to_le_bytes());
    refused(decompress(&archive));
    refused(verify(&archive));
}

/// Case 7: bytes after the last block.
#[test]
fn bytes_after_the_last_block_are_refused() {
    let mut archive = archive_of(&sample());
    archive.extend_from_slice(b"extra");
    refused(decompress(&archive));
    refused(verify(&archive));
}

#[test]
fn a_block_count_far_beyond_the_input_is_refused() {
    let mut archive = archive_of(&sample());
    change_header(&mut archive, |header| {
        header[6..10].copy_from_slice(&u32::MAX.to_le_bytes());
    });
    refused(decompress(&archive));
    refused(verify(&archive));
    refused(inspect(&archive));
}

#[test]
fn a_block_that_reaches_past_the_end_of_the_input_is_refused() {
    let mut archive = archive_of(&sample());
    let entry = HEADER_BASE_LEN;
    archive[entry..entry + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    refused(decompress(&archive));
    refused(verify(&archive));
}

// ── One block: the pivot and the two parts ──────────────────────────────────

/// Case 2: a pivot beyond the end of the block.
#[test]
fn a_pivot_past_the_end_of_the_block_is_refused() {
    let block = block_of(100, 1, &[lit(b'a'), lit(b'b')]);
    refused(decompress_block(&block, 2));
}

#[test]
fn a_left_part_that_is_not_as_long_as_the_pivot_says_is_refused() {
    // Four bytes, two tokens on the left, but the pivot says three.
    let block = block_of(3, 2, &[lit(b'a'), lit(b'b'), lit(b'c'), lit(b'd')]);
    refused(decompress_block(&block, 4));
}

#[test]
fn more_left_tokens_than_tokens_is_refused() {
    let block = block_of(2, 9, &[lit(b'a'), lit(b'b')]);
    refused(decompress_block(&block, 2));
}

// ── One block: copies ───────────────────────────────────────────────────────

/// Case 3: a copy from distance zero has nothing to copy.
#[test]
fn a_copy_from_distance_zero_is_refused() {
    let tokens = [lit(b'a'), lit(b'b'), lit(b'c'), lit(b'd'), copy(0, 4)];
    let block = block_of(8, 5, &tokens);
    refused(decompress_block(&block, 8));
}

/// Case 3: a copy from before the first byte.
#[test]
fn a_copy_from_before_the_start_is_refused() {
    let block = block_of(5, 2, &[lit(b'a'), copy(5, 4)]);
    refused(decompress_block(&block, 5));
}

/// The part after the pivot starts with no history: it cannot copy from the
/// part before it.
#[test]
fn a_copy_across_the_pivot_is_refused() {
    let tokens = [lit(b'a'), lit(b'b'), lit(b'c'), lit(b'd'), copy(4, 4)];
    let block = block_of(4, 4, &tokens);
    refused(decompress_block(&block, 8));
}

/// A copy of no bytes makes no progress, so the number of tokens would have
/// no limit.
#[test]
fn a_copy_of_no_bytes_is_refused() {
    let tokens = [lit(b'a'), lit(b'b'), lit(b'c'), lit(b'd'), copy(1, 0)];
    let block = block_of(4, 5, &tokens);
    refused(decompress_block(&block, 4));
}

// ── One block: its length ───────────────────────────────────────────────────

/// Case 4: a block that decodes to more than it should.
#[test]
fn a_block_that_grows_past_its_length_is_refused() {
    let tokens = vec![lit(b'a'); 10];
    let block = block_of(4, 4, &tokens);
    refused(decompress_block(&block, 4));
}

/// Case 4, with a copy: one token that alone is longer than the block.
#[test]
fn a_copy_that_runs_past_the_length_of_the_block_is_refused() {
    let block = block_of(8, 2, &[lit(b'a'), copy(1, 258)]);
    refused(decompress_block(&block, 8));
}

#[test]
fn a_block_that_ends_short_of_its_length_is_refused() {
    let block = block_of(2, 2, &[lit(b'a'), lit(b'b')]);
    refused(decompress_block(&block, 4));
}

// ── One block: the code table ───────────────────────────────────────────────

/// Case 6: a code longer than the longest allowed.
#[test]
fn a_code_length_over_fifteen_is_refused() {
    let mut block = valid_block(&sample());
    let (_, first) = table_of(&block);
    block[first + 2] = 16;
    refused(decompress_block(&block, sample().len()));
}

/// Case 6: a code of no bits.
#[test]
fn a_code_length_of_zero_is_refused() {
    let mut block = valid_block(&sample());
    let (_, first) = table_of(&block);
    block[first + 2] = 0;
    refused(decompress_block(&block, sample().len()));
}

/// Case 6: a symbol that does not exist.
#[test]
fn a_symbol_beyond_the_last_one_is_refused() {
    let mut block = valid_block(&sample());
    let (_, first) = table_of(&block);
    block[first..first + 2].copy_from_slice(&600u16.to_le_bytes());
    refused(decompress_block(&block, sample().len()));
}

/// Case 6: the same symbol twice.
#[test]
fn a_symbol_listed_twice_is_refused() {
    let mut block = valid_block(&sample());
    let (count, first) = table_of(&block);
    assert!(count >= 2);
    let symbol = [block[first], block[first + 1]];
    block[first + 3..first + 5].copy_from_slice(&symbol);
    refused(decompress_block(&block, sample().len()));
}

/// Case 6: more codes than their lengths have room for.
#[test]
fn a_table_with_more_codes_than_fit_is_refused() {
    let mut block = valid_block(&sample());
    let (count, first) = table_of(&block);
    assert!(count >= 3);
    for entry in 0..count {
        block[first + entry * 3 + 2] = 1;
    }
    refused(decompress_block(&block, sample().len()));
}

#[test]
fn a_table_with_no_codes_is_refused() {
    let block = block_with_table(&[], &[0, 0, 0, 0]);
    refused(decompress_block(&block, 4));
}

/// A table that has no end-of-block code can never end.
#[test]
fn a_table_without_the_end_code_is_refused() {
    let block = block_with_table(&[(b'a' as u16, 1), (b'b' as u16, 1)], &[0, 0, 0, 0]);
    refused(decompress_block(&block, 32));
}

// ── One block: the bit stream ───────────────────────────────────────────────

/// Case 6: the bits end before the end-of-block code. `a` has the code of
/// one zero bit here, so a reader that takes missing bits for zeros reads
/// `a` for ever.
#[test]
fn bits_that_end_before_the_end_code_are_refused() {
    let block = block_with_table(&[(b'a' as u16, 1), (515, 1)], &[0, 0]);
    refused(decompress_block(&block, 100));
}

#[test]
fn bytes_after_the_end_code_in_a_block_are_refused() {
    let mut block = valid_block(&sample());
    block.extend_from_slice(&[0, 0, 0]);
    refused(decompress_block(&block, sample().len()));
}

// ── Everything at once ──────────────────────────────────────────────────────

/// Every cut of a small archive, and every byte of it changed, must come
/// back as an answer. What the answer is does not matter here, only that
/// there is one. Both with the header checksum as it is (the change is
/// caught early) and made to fit again (the change reaches the decoder).
#[test]
fn no_cut_and_no_changed_byte_makes_the_decoder_fall_over() {
    let plain = sample();
    let archive = archive_of(&plain);

    for cut in 0..archive.len() {
        let _ = decompress(&archive[..cut]);
        let _ = verify(&archive[..cut]);
        let _ = inspect(&archive[..cut]);
    }

    for at in 0..archive.len() {
        for change in [0x01u8, 0x80, 0xFF] {
            let mut bad = archive.clone();
            bad[at] ^= change;
            if let Ok(out) = decompress(&bad) {
                // A change the checks cannot see must not change the result.
                assert_eq!(out, plain, "byte {at} changed, and wrong bytes came back");
            }
            let _ = verify(&bad);

            if at < 22 {
                change_header(&mut bad, |_| {});
                let _ = decompress(&bad);
                let _ = verify(&bad);
                let _ = inspect(&bad);
            }
        }
    }

    // The same for the block alone, where no checksum stands in front.
    let block = valid_block(&plain);
    for cut in 0..block.len() {
        let _ = decompress_block(&block[..cut], plain.len());
    }
    for at in 0..block.len() {
        for change in [0x01u8, 0x80, 0xFF] {
            let mut bad = block.clone();
            bad[at] ^= change;
            if let Ok(out) = decompress_block(&bad, plain.len()) {
                assert_eq!(out.len(), plain.len(), "byte {at}: wrong length came back");
            }
        }
    }
}

/// A valid one-block archive made by hand decodes: the helpers above build
/// what the decoder accepts, so a refusal in the tests above is about the
/// one thing each of them changed.
#[test]
fn the_helpers_build_valid_blocks() {
    let tokens = [lit(b'a'), lit(b'b'), lit(b'c'), lit(b'd'), copy(4, 4)];
    let block = block_of(0, 0, &tokens);
    let plain = b"abcdabcd";
    assert_eq!(decompress_block(&block, 8).unwrap(), plain);

    let header = PpmoHeader {
        version: openpresser::format::VERSION_1,
        flags: 0,
        block_count: 1,
        original_size: 8,
        block_size: 65536,
    };
    let entry = BlockEntry {
        compressed_len: block.len() as u32,
        uncompressed_len: 8,
        crc32: crc32(plain),
    };
    let mut archive = write_header(&header, &[entry]);
    archive.extend_from_slice(&block);
    assert_eq!(decompress(&archive).unwrap(), plain);
}
