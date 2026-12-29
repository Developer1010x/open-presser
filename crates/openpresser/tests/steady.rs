//! An `Encoder` and a `Decoder` take their working memory once.
//!
//! This file is its own test program, with an allocator that counts every
//! request for memory. One test only: tests in one program run side by side
//! and would count each other's requests.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use openpresser::{BlockKind, Decoder, Encoder};

struct Counting;

static REQUESTS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is passed on to the system allocator unchanged; the
// only addition is a count kept on the side.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        REQUESTS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        REQUESTS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const BLOCK: usize = 65536;

/// Blocks of very different kinds, all one block long or shorter: bytes
/// that do not compress, text, one value repeated, text with noise in it, a
/// short block, and an empty one.
fn blocks() -> Vec<Vec<u8>> {
    // Bytes with nothing to find in them (xorshift64*).
    let noise = |seed: u64, len: usize| -> Vec<u8> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..len)
            .map(|_| {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
            })
            .collect()
    };
    let text = |from: usize, len: usize| -> Vec<u8> {
        b"It was the best of times, it was the worst of times, it was the age of wisdom. "
            .iter()
            .copied()
            .cycle()
            .skip(from)
            .take(len)
            .collect()
    };
    let mut mixed = text(5, BLOCK);
    for (i, byte) in noise(3, BLOCK).into_iter().enumerate() {
        if (i / 300) % 4 == 1 {
            mixed[i] = byte;
        }
    }
    vec![
        noise(1, BLOCK),
        text(0, BLOCK),
        vec![0u8; BLOCK],
        mixed,
        noise(2, BLOCK),
        text(17, 1000),
        Vec::new(),
        text(40, BLOCK),
        noise(9, 7),
        vec![0xFFu8; BLOCK],
    ]
}

/// The first block is the worst there is: a full block of bytes that do not
/// compress, where every byte is its own token. After it, no block of that
/// length or shorter, of any content, makes the encoder or the decoder ask
/// for memory, in either form of a block.
#[test]
fn after_the_first_block_no_memory_is_asked_for() {
    let blocks = blocks();
    let mut encoder = Encoder::new(32);
    let mut decoder = Decoder::new();
    let mut packed = Vec::new();
    let mut either = Vec::new();
    let mut back = Vec::new();
    // What is compared at the end, made before the counting starts.
    let mut wrong = 0usize;
    let mut kinds = [0usize; 2];

    // The first block, and both forms of it through the decoder.
    encoder.pack_block(&blocks[0], &mut packed);
    decoder
        .decompress_block(BlockKind::Packed, &packed, blocks[0].len(), &mut back)
        .unwrap();
    let kind = encoder.compress_block(&blocks[0], &mut either);
    decoder
        .decompress_block(kind, &either, blocks[0].len(), &mut back)
        .unwrap();

    let before = REQUESTS.load(Ordering::Relaxed);
    for _ in 0..3 {
        for block in &blocks {
            encoder.pack_block(block, &mut packed);
            if decoder
                .decompress_block(BlockKind::Packed, &packed, block.len(), &mut back)
                .is_err()
                || back != *block
            {
                wrong += 1;
            }

            let kind = encoder.compress_block(block, &mut either);
            kinds[(kind == BlockKind::Stored) as usize] += 1;
            if decoder
                .decompress_block(kind, &either, block.len(), &mut back)
                .is_err()
                || back != *block
            {
                wrong += 1;
            }
        }
    }
    let asked = REQUESTS.load(Ordering::Relaxed) - before;

    assert_eq!(wrong, 0, "blocks that did not come back as they went in");
    // Both forms occurred, or half of this test tested nothing.
    assert!(
        kinds[0] > 0 && kinds[1] > 0,
        "packed {}, stored {}",
        kinds[0],
        kinds[1]
    );
    assert_eq!(
        asked,
        0,
        "memory was asked for {asked} times while coding {} blocks after the first",
        3 * blocks.len()
    );
}
