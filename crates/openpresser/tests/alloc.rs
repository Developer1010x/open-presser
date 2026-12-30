//! The decoder takes memory for what it was really sent, not for what the
//! input says it will be.
//!
//! This file is its own test program, with an allocator that remembers the
//! largest single request. One test only: tests in one program run side by
//! side and would see each other's requests.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use openpresser::format::{write_header, BlockEntry, PpmoHeader};
use openpresser::huffman::BitWriter;
use openpresser::{decompress_with_limits, verify_with_limits, DecodeLimits, EngineError};

struct Watching;

static LARGEST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is passed on to the system allocator unchanged; the
// only addition is a number kept on the side.
unsafe impl GlobalAlloc for Watching {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LARGEST.fetch_max(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LARGEST.fetch_max(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Watching = Watching;

/// A one-block archive around `block`, which claims `claimed` bytes.
fn archive_around(block: &[u8], claimed: u32) -> Vec<u8> {
    let header = PpmoHeader {
        version: openpresser::format::VERSION_1,
        flags: 0,
        block_count: 1,
        original_size: claimed as u64,
        block_size: claimed,
    };
    let entry = BlockEntry {
        compressed_len: block.len() as u32,
        uncompressed_len: claimed,
        crc32: 0,
    };
    let mut archive = write_header(&header, &[entry]);
    archive.extend_from_slice(block);
    archive
}

/// The start of a block: pivot, left token count, and a table of two codes
/// of one bit each, `symbol` (code 0) and the end code (code 1).
fn block_start(pivot: u32, left_count: u32, symbol: u16) -> Vec<u8> {
    let mut block = Vec::new();
    block.extend_from_slice(&pivot.to_le_bytes());
    block.extend_from_slice(&left_count.to_le_bytes());
    block.extend_from_slice(&2u16.to_le_bytes());
    block.extend_from_slice(&symbol.to_le_bytes());
    block.push(1);
    block.extend_from_slice(&515u16.to_le_bytes());
    block.push(1);
    block
}

/// The decoder is run on `archive` with the given limits, and the largest
/// single request for memory it made is returned with its answer.
fn largest_request(archive: &[u8], limits: &DecodeLimits) -> (Result<Vec<u8>, EngineError>, usize) {
    LARGEST.store(0, Ordering::Relaxed);
    let unpacked = decompress_with_limits(archive, limits);
    let verified = verify_with_limits(archive, limits);
    let largest = LARGEST.load(Ordering::Relaxed);
    assert_eq!(unpacked.is_ok(), verified.is_ok());
    (unpacked, largest)
}

/// Two blocks whose tokens are not what the block claims to be. Each must
/// be refused before memory is taken for the claim.
#[test]
fn a_block_is_refused_without_taking_the_memory_it_claims() {
    // 1. A block that says it holds 4 GiB less one byte, and really holds
    // about two million one-bit literals in 256 KiB. No limits set, as the
    // command line tool runs. The tokens do not add up to the claim.
    // Allowed: 64 MiB. The list of the tokens that really arrived needs
    // about 25 MiB as it grows.
    let claimed = u32::MAX;
    let bits = vec![0u8; 256 * 1024];
    let mut block = block_start(claimed, (bits.len() * 8) as u32, b'a' as u16);
    block.extend_from_slice(&bits);
    block.push(0x80); // the end code
    let archive = archive_around(&block, claimed);

    let (answer, largest) = largest_request(&archive, &DecodeLimits::UNLIMITED);
    assert!(matches!(answer, Err(EngineError::LengthMismatch)));
    assert!(
        largest < 64 * 1024 * 1024,
        "one request of {largest} bytes for an input of {} bytes",
        archive.len()
    );

    // 2. A block whose tokens DO add up to its claim of 16 MiB, under the
    // default limits: 65,025 copies of 258 bytes each. But the first copy
    // has nothing before it to copy from, so not one byte can be made.
    // Allowed: 4 MiB. The token list is under half of one.
    let copies: u32 = 65_025;
    let claimed = copies * 258;
    let mut bits = BitWriter::new();
    for _ in 0..copies {
        bits.write_bits(0, 1); // the code of "copy 258 bytes"
        bits.write_bits(1, 16); // from one byte back
    }
    bits.write_bits(1, 1); // the end code
    let mut block = block_start(claimed, copies, 256 + 258);
    block.extend_from_slice(&bits.finish());
    let archive = archive_around(&block, claimed);

    let (answer, largest) = largest_request(&archive, &DecodeLimits::default());
    assert!(matches!(answer, Err(EngineError::InvalidMatch)));
    assert!(
        largest < 4 * 1024 * 1024,
        "one request of {largest} bytes for an input of {} bytes",
        archive.len()
    );

    // 3. A header that says a million blocks follow, within the default
    // limits, and then nothing: 26 bytes in all. Their directory would be
    // 12 MB. No memory is taken for it on the header's word, by either way
    // in. Allowed: 64 KiB (a reader's own buffers are a few kilobytes).
    let header = PpmoHeader {
        version: openpresser::format::VERSION,
        flags: 0,
        block_count: 1_000_000,
        original_size: 1_000_000,
        block_size: 1,
    };
    let archive = write_header(&header, &[]);
    assert_eq!(archive.len(), 26);

    let (answer, largest) = largest_request(&archive, &DecodeLimits::default());
    assert!(matches!(answer, Err(EngineError::Truncated)));
    assert!(largest < 64 * 1024, "one request of {largest} bytes");

    LARGEST.store(0, Ordering::Relaxed);
    let reader = openpresser::ArchiveReader::new(&archive[..]);
    let largest = LARGEST.load(Ordering::Relaxed);
    assert!(matches!(reader, Err(EngineError::Truncated)));
    assert!(largest < 64 * 1024, "one request of {largest} bytes");
    // 4. Format version 2: a packed block of 44 bytes that says it holds
    // 16 million, and really makes 259 (one byte, and one copy of 258).
    // The output is given room for what 44 bytes of input can stand for at
    // the most, 1,032 bytes for each, and not for the claim.
    // Allowed: 256 KiB.
    let claimed: u32 = 16_000_000;
    let mut block = vec![1u8]; // packed
    let mut maps = [0u8; 40];
    for symbol in [0usize, 256, 285] {
        maps[symbol / 8] |= 1 << (symbol % 8);
    }
    maps[36] |= 1; // distance symbol 0: one byte back
    block.extend_from_slice(&maps);
    // Code lengths: byte 0 two bits, the end two, "copy 258" one; the
    // distance one. So "copy 258" is `0`, byte 0 is `10`, the end is `11`.
    block.extend_from_slice(&[0x22, 0x11]);
    // Byte 0; copy 258 from one back; the end.
    block.push(0b1000_1100);
    let header = PpmoHeader {
        version: openpresser::format::VERSION_2,
        flags: 0,
        block_count: 1,
        original_size: claimed as u64,
        block_size: claimed,
    };
    let entry = BlockEntry {
        compressed_len: block.len() as u32,
        uncompressed_len: claimed,
        crc32: 0,
    };
    let mut archive = write_header(&header, &[entry]);
    archive.extend_from_slice(&block);

    let (answer, largest) = largest_request(&archive, &DecodeLimits::default());
    assert!(matches!(answer, Err(EngineError::LengthMismatch)));
    assert!(largest < 256 * 1024, "one request of {largest} bytes");

    // The same block with the length it really makes is read.
    let plain = vec![0u8; 259];
    let header = PpmoHeader {
        original_size: 259,
        block_size: 259,
        ..header
    };
    let entry = BlockEntry {
        compressed_len: block.len() as u32,
        uncompressed_len: 259,
        crc32: openpresser::format::crc32(&plain),
    };
    let mut archive = write_header(&header, &[entry]);
    archive.extend_from_slice(&block);
    let (answer, _) = largest_request(&archive, &DecodeLimits::default());
    assert!(answer.unwrap() == plain);

    // 5. Format version 2: a block that says it holds 1,000 bytes, and
    // whose 900 bytes of bits are 3,600 copies of 258 bytes each: 900 KB if
    // they were carried out. A copy that would take the block past its
    // length is refused before it is made, so the output never grows past
    // the 1,000 bytes it was given room for. Allowed: 256 KiB (the largest
    // request is a decode table, about 40 KB).
    let claimed: u32 = 1000;
    let mut block = block[..43].to_vec(); // the kind and the same tables
    block.push(0b1000_0000); // byte 0, then copies
    block.extend_from_slice(&[0u8; 899]);
    let header = PpmoHeader {
        version: openpresser::format::VERSION_2,
        flags: 0,
        block_count: 1,
        original_size: claimed as u64,
        block_size: claimed,
    };
    let entry = BlockEntry {
        compressed_len: block.len() as u32,
        uncompressed_len: claimed,
        crc32: 0,
    };
    let mut archive = write_header(&header, &[entry]);
    archive.extend_from_slice(&block);
    let (answer, largest) = largest_request(&archive, &DecodeLimits::default());
    assert!(matches!(answer, Err(EngineError::LengthMismatch)));
    assert!(largest < 256 * 1024, "one request of {largest} bytes");
}
