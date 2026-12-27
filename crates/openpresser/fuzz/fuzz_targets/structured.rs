//! A valid archive with a few bytes changed, and the header checksum made
//! to fit again.
//!
//! Random bytes almost never get past the magic number and the header
//! checksum. This target starts behind them: it takes an archive the
//! compressor made, sets bytes the fuzzer chooses, and recomputes the header
//! checksum so the change reaches the code that reads the header fields, the
//! directory, the tables and the bits.
//!
//! Input: one byte that picks the archive (its top bit leaves the checksum
//! alone, so that path is covered too), then groups of three bytes, each
//! "set the byte at this offset to this value".

#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use openpresser::format::crc32;
use openpresser::{
    compress, decompress_with_limits, inspect, verify_with_limits, CompressOptions, DecodeLimits,
};

const LIMITS: DecodeLimits = DecodeLimits {
    max_block_bytes: 1 << 20,
    max_total_bytes: 8 << 20,
};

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

fuzz_target!(|data: &[u8]| {
    let Some((&pick, changes)) = data.split_first() else {
        return;
    };
    let all = archives();
    let mut archive = all[(pick & 0x7F) as usize % all.len()].clone();

    for change in changes.chunks_exact(3) {
        let at = u16::from_le_bytes([change[0], change[1]]) as usize % archive.len();
        archive[at] = change[2];
    }
    if pick & 0x80 == 0 {
        let sum = crc32(&archive[..22]);
        archive[22..26].copy_from_slice(&sum.to_le_bytes());
    }

    let unpacked = decompress_with_limits(&archive, &LIMITS);
    let verified = verify_with_limits(&archive, &LIMITS);
    let inspected = inspect(&archive);

    assert_eq!(unpacked.is_ok(), verified.is_ok());
    if let Ok(bytes) = &unpacked {
        let info = inspected
            .as_ref()
            .expect("decodes, so the header is readable");
        assert_eq!(bytes.len() as u64, info.original_size);
    }
});
