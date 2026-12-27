//! The decoder takes memory for what it was really sent, not for what the
//! input says it will be.
//!
//! This file is its own test program, with an allocator that remembers the
//! largest single request. One test only: tests in one program run side by
//! side and would see each other's requests.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use openpresser::format::{write_header, BlockEntry, PpmoHeader};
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

/// One block that says it holds 4 GiB less one byte, with a pivot to match,
/// and really holds about two million one-bit tokens in 256 KiB. With no
/// limits set, as the command line tool runs.
///
/// The tokens that were sent do not add up to the length that was claimed,
/// so the answer is an error, and it must come before memory is taken for
/// the claim. The largest request allowed here is 64 MiB: the list of the
/// two million tokens that really arrived needs about 25 MiB as it grows.
#[test]
fn a_block_that_claims_four_gigabytes_is_refused_without_taking_them() {
    let claimed = u32::MAX;
    let bits = vec![0u8; 256 * 1024];
    let tokens = (bits.len() * 8) as u32;

    let mut block = Vec::new();
    block.extend_from_slice(&claimed.to_le_bytes()); // pivot
    block.extend_from_slice(&tokens.to_le_bytes()); // left token count
    block.extend_from_slice(&2u16.to_le_bytes()); // two codes of one bit:
    block.extend_from_slice(&(b'a' as u16).to_le_bytes()); // `a` is 0,
    block.push(1);
    block.extend_from_slice(&515u16.to_le_bytes()); // the end code is 1
    block.push(1);
    block.extend_from_slice(&bits);
    block.push(0x80); // the end code

    let header = PpmoHeader {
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

    LARGEST.store(0, Ordering::Relaxed);
    let unpacked = decompress_with_limits(&archive, &DecodeLimits::UNLIMITED);
    let verified = verify_with_limits(&archive, &DecodeLimits::UNLIMITED);
    let largest = LARGEST.load(Ordering::Relaxed);

    assert!(matches!(unpacked, Err(EngineError::LengthMismatch)));
    assert!(matches!(verified, Err(EngineError::LengthMismatch)));
    assert!(
        largest < 64 * 1024 * 1024,
        "one request of {largest} bytes for an input of {} bytes",
        archive.len()
    );
}
