//! What each fuzz target does with one input.
//!
//! Kept apart from the targets so that the same code runs in two places:
//! under the fuzzer (`fuzz_targets/`, nightly compiler, sanitizer), and in
//! the ordinary test `tests/fuzz_inputs.rs`, which replays every saved input
//! on every `cargo test`. A crash the fuzzer finds once is then a test for
//! good.
//!
//! Every function takes any bytes and must return. A panic is a finding.

use std::sync::OnceLock;

use openpresser::block::decompress_block as decode_block;
use openpresser::format::crc32;
use openpresser::huffman::{decode_tokens, deserialise_table as read_table};
use openpresser::{
    compress, decompress_with_limits, inspect, verify, verify_with_limits, CompressOptions,
    DecodeLimits,
};

/// Small, so that a run spends its time on many inputs, not on a few big
/// ones. The fuzzer's own memory limit stands behind these.
const LIMITS: DecodeLimits = DecodeLimits {
    max_block_bytes: 1 << 20,
    max_total_bytes: 8 << 20,
    max_blocks: 1 << 16,
};

/// The three calls that take a whole archive must answer, and agree.
fn whole_archive(archive: &[u8]) {
    let unpacked = decompress_with_limits(archive, &LIMITS);
    let verified = verify_with_limits(archive, &LIMITS);
    let inspected = inspect(archive);

    // `verify` decodes the same blocks and checks the same sums.
    assert_eq!(unpacked.is_ok(), verified.is_ok());
    if let Ok(bytes) = &unpacked {
        // What decodes had a readable header, and is as long as it said.
        let info = inspected
            .as_ref()
            .expect("decodes, so the header is readable");
        assert_eq!(bytes.len() as u64, info.original_size);
        assert!(bytes.len() as u64 <= LIMITS.max_total_bytes);
    }
}

/// Any bytes at all as an archive.
pub fn decompress(data: &[u8]) {
    whole_archive(data);
}

/// One block, with the length it is expected to have chosen by the input:
/// its first three bytes (up to 1 MiB). No checksum stands in front of a
/// block, so every byte reaches the decoder.
pub fn decompress_block(data: &[u8]) {
    let Some((length, block)) = data.split_first_chunk::<3>() else {
        return;
    };
    let expected = u32::from_le_bytes([length[0], length[1], length[2], 0]) as usize & 0xF_FFFF;

    if let Ok(bytes) = decode_block(block, expected) {
        // Never more and never fewer bytes than the caller asked for.
        assert_eq!(bytes.len(), expected);
    }
}

/// The code table of a block, and then tokens read with it from whatever
/// follows. A table that is accepted must be usable.
pub fn deserialise_table(data: &[u8]) {
    let Ok((table, used)) = read_table(data) else {
        return;
    };
    assert!(used <= data.len());
    if let Ok(tokens) = decode_tokens(&table, &data[used..], 4096) {
        assert!(tokens.len() <= 4096);
    }
}

const BLOCK_SIZES: [usize; 8] = [1, 2, 3, 7, 64, 1000, 4096, 65536];

/// Compress, restore, compare. The first two bytes choose the block size
/// and the search depth; the rest is the data.
pub fn roundtrip(data: &[u8]) {
    let Some((choice, plain)) = data.split_first_chunk::<2>() else {
        return;
    };
    let block_size = BLOCK_SIZES[choice[0] as usize % BLOCK_SIZES.len()];
    let max_depth = choice[1] as usize % 65;
    // Every block costs a table of 32,768 entries on each side today, so an
    // input cut into many blocks makes a run crawl. At most eight blocks.
    //
    // For the largest block size, the default one, how many blocks there
    // are depends on how long an input the fuzzer is allowed to make: this
    // target is run with `-max_len=200000`, which is three blocks, two of
    // them full. With a shorter limit it would never make a full block.
    let plain = &plain[..plain.len().min(block_size * 8)];

    let options = CompressOptions {
        block_size,
        max_depth,
        parallel: false,
    };
    let archive = compress(plain, &options).expect("these options are valid");

    let info = inspect(&archive).expect("our own archive has a readable header");
    assert_eq!(info.original_size, plain.len() as u64);
    assert_eq!(info.block_size as usize, block_size);

    let restored = decompress_with_limits(&archive, &DecodeLimits::UNLIMITED)
        .expect("our own archive decodes");
    assert!(restored == plain, "the restored bytes differ");
    // Within the default limits too, which these sizes are far below.
    verify(&archive).expect("our own archive verifies");
}

/// Archives of several shapes: one block and many, text and bytes that do
/// not compress, a last block shorter than the others, and the empty one.
fn archives() -> &'static [Vec<u8>] {
    static ARCHIVES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    ARCHIVES.get_or_init(|| {
        let text = b"the cat and the dog and the cat and the bird. ".repeat(12);
        let noise: Vec<u8> = (0..700u64)
            .map(|i| {
                (i.wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407)
                    >> 56) as u8
            })
            .collect();
        let zeros = vec![0u8; 3000];
        let mut made = Vec::new();
        for (plain, block_size) in [
            (&text[..], 65536),
            (&text[..], 100),
            (&noise[..], 65536),
            (&noise[..], 256),
            (&zeros[..], 1024),
            (&text[..7], 3),
            (&b""[..], 65536),
        ] {
            let options = CompressOptions {
                block_size,
                max_depth: 32,
                parallel: false,
            };
            made.push(compress(plain, &options).expect("valid options"));
        }
        made
    })
}

/// A valid archive with a few bytes changed, and the header checksum made
/// to fit again.
///
/// Random bytes almost never get past the magic number and the header
/// checksum. This starts behind them. The first byte picks the archive (its
/// top bit leaves the checksum alone, so that path is covered too); then
/// come groups of three bytes, each "set the byte at this offset to this
/// value".
pub fn structured(data: &[u8]) {
    let Some((&pick, changes)) = data.split_first() else {
        return;
    };
    let all = archives();
    let mut archive = all[(pick & 0x7F) as usize % all.len()].clone();

    for change in changes.as_chunks::<3>().0 {
        let at = u16::from_le_bytes([change[0], change[1]]) as usize % archive.len();
        archive[at] = change[2];
    }
    if pick & 0x80 == 0 {
        let sum = crc32(&archive[..22]);
        archive[22..26].copy_from_slice(&sum.to_le_bytes());
    }
    whole_archive(&archive);
}
