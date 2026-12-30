//! Archives of format version 1, made by the compressor before its inside
//! was rebuilt and before version 2 existed, kept as files.
//!
//! Two promises hang on them:
//!
//! - **Every build goes on reading them**, to the same bytes. Version 2 of
//!   the format did not take the reader of version 1 away.
//! - **`compress_v1` goes on making exactly these bytes.** Version 1 has
//!   no stored version of "what the compressor chooses": a change in how
//!   its matches are found, where the pivot falls, or how code lengths are
//!   picked would change its archives without failing any round-trip test.
//!
//! To make them again after a change that is MEANT to alter what
//! `compress_v1` writes:
//!
//! ```sh
//! OPENPRESSER_WRITE_GOLDEN=1 cargo test -p openpresser --test golden
//! ```
//!
//! and say why in the commit.

use std::path::PathBuf;

use openpresser::format::crc32;
use openpresser::{compress_v1, decompress, verify, CompressOptions};

fn folder() -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/golden"
    ))
}

fn writing() -> bool {
    std::env::var_os("OPENPRESSER_WRITE_GOLDEN").is_some()
}

/// The kept archives live in `testdata/` at the root of the repository,
/// which a packaged copy of the crate does not have. A git clone has them,
/// and there every one of them is compared.
fn packaged() -> bool {
    let absent = !writing() && !folder().is_dir();
    if absent {
        eprintln!("skipping: testdata/golden is outside the packaged crate");
    }
    absent
}

fn text(len: usize) -> Vec<u8> {
    b"It was the best of times, it was the worst of times, it was the age of wisdom, \
it was the age of foolishness, it was the epoch of belief. "
        .iter()
        .copied()
        .cycle()
        .take(len)
        .collect()
}

fn noise(len: usize) -> Vec<u8> {
    (0..len as u64)
        .map(|i| {
            (i.wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407)
                >> 56) as u8
        })
        .collect()
}

/// Text with stretches of noise in it, so that pivots, long and short
/// matches, and literals all occur in one block.
fn mixed(len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let words = text(len);
    let bytes = noise(len);
    for (i, chunk) in words.chunks(97).enumerate() {
        if i % 5 == 3 {
            out.extend_from_slice(&bytes[..chunk.len()]);
        } else {
            out.extend_from_slice(chunk);
        }
    }
    out
}

/// `(name, input, block size, depth)`.
fn cases() -> Vec<(&'static str, Vec<u8>, usize, usize)> {
    vec![
        ("empty", Vec::new(), 65536, 32),
        ("one-byte", vec![b'X'], 65536, 32),
        ("seven-bytes", b"abcabca".to_vec(), 65536, 32),
        ("nine-bytes", b"abcabcabc".to_vec(), 65536, 32),
        ("zeros-3000", vec![0u8; 3000], 65536, 32),
        ("zeros-3000-blocks-1024", vec![0u8; 3000], 1024, 32),
        ("text-6000", text(6000), 65536, 32),
        ("text-6000-depth-0", text(6000), 65536, 0),
        ("text-6000-depth-1", text(6000), 65536, 1),
        ("text-6000-depth-2", text(6000), 65536, 2),
        ("text-6000-depth-64", text(6000), 65536, 64),
        ("text-6000-blocks-1000", text(6000), 1000, 32),
        ("text-700-blocks-64", text(700), 64, 32),
        ("text-40-blocks-3", text(40), 3, 32),
        ("text-20-blocks-1", text(20), 1, 32),
        ("noise-700", noise(700), 65536, 32),
        ("noise-700-blocks-256", noise(700), 256, 32),
        ("mixed-9000", mixed(9000), 65536, 32),
        ("mixed-9000-blocks-4096", mixed(9000), 4096, 8),
        ("text-70000-two-blocks", text(70000), 65536, 32),
    ]
}

#[test]
fn the_compressor_still_makes_the_same_archives() {
    if packaged() {
        return;
    }
    let folder = folder();
    if writing() {
        std::fs::create_dir_all(&folder).unwrap();
    }
    for (name, plain, block_size, max_depth) in cases() {
        // With threads and without must give the same blocks; the header
        // says which was asked for, so the two archives differ in that bit.
        for parallel in [false, true] {
            let options = CompressOptions::default()
                .with_block_size(block_size)
                .with_max_depth(max_depth)
                .with_parallel(parallel);
            let made = compress_v1(&plain, &options).unwrap();
            let file = folder.join(format!(
                "{name}{}.ppmo",
                if parallel { ".parallel" } else { "" }
            ));
            if writing() {
                std::fs::write(&file, &made).unwrap();
                continue;
            }
            let kept = std::fs::read(&file)
                .unwrap_or_else(|_| panic!("{} is part of the repository", file.display()));
            assert!(
                made == kept,
                "{name} (parallel: {parallel}): the compressor no longer makes the kept archive"
            );
            assert!(
                decompress(&kept).unwrap() == plain,
                "{name}: decodes wrongly"
            );
            verify(&kept).unwrap();
        }
    }
}

/// Archives of format version 2, made once and kept: every later build
/// must read them, to the same bytes.
///
/// Unlike the archives of version 1 above, the compressor is NOT held to
/// making these same bytes again. How it finds matches may get better; an
/// archive made today must stay readable all the same.
///
/// So they are not made again together with the others. Only
/// `OPENPRESSER_WRITE_GOLDEN_V2=1` writes them, and that is for one case:
/// until the first release that writes version 2, the format itself may
/// still change. After that release, never.
#[test]
fn archives_of_version_2_made_once_are_still_read() {
    if !folder().is_dir() {
        eprintln!("skipping: testdata/golden is outside the packaged crate");
        return;
    }
    let folder = folder();
    for (name, plain, block_size, max_depth) in cases() {
        let file = folder.join(format!("v2-{name}.ppmo"));
        if std::env::var_os("OPENPRESSER_WRITE_GOLDEN_V2").is_some() {
            let options = CompressOptions::default()
                .with_block_size(block_size)
                .with_max_depth(max_depth)
                .with_parallel(false);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(&file, openpresser::compress(&plain, &options).unwrap()).unwrap();
            continue;
        }
        let kept = std::fs::read(&file)
            .unwrap_or_else(|_| panic!("{} is part of the repository", file.display()));
        assert_eq!(kept[4], 2, "{name}: not an archive of version 2");
        assert!(
            decompress(&kept).unwrap() == plain,
            "{name}: decodes wrongly"
        );
        verify(&kept).unwrap();
    }
}

/// The whole sample text, which is too large to keep a second time as an
/// archive: its length and checksum are kept instead.
#[test]
fn the_sample_text_still_compresses_to_the_same_bytes() {
    if packaged() {
        return;
    }
    let plain = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/dickens.txt"
    ))
    .expect("testdata/dickens.txt is part of the repository");
    let file = folder().join("dickens.sums");

    let mut lines = String::new();
    for (max_depth, parallel) in [(32, false), (32, true), (4, false)] {
        let options = CompressOptions::default()
            .with_block_size(65536)
            .with_max_depth(max_depth)
            .with_parallel(parallel);
        let made = compress_v1(&plain, &options).unwrap();
        // The header is written out, and only what follows it is summed. A
        // CRC over the whole archive could not see a change in the header:
        // the header ends with its own CRC, and a CRC over "bytes, then the
        // CRC of those bytes" comes out the same whatever the bytes are.
        let header: String = made[..26].iter().map(|b| format!("{b:02x}")).collect();
        lines.push_str(&format!(
            "depth {max_depth} parallel {parallel}: {} bytes, header {header}, crc32 of the rest {:08x}\n",
            made.len(),
            crc32(&made[26..])
        ));
    }
    if writing() {
        std::fs::create_dir_all(folder()).unwrap();
        std::fs::write(&file, &lines).unwrap();
        return;
    }
    let kept = std::fs::read_to_string(&file).expect("dickens.sums is part of the repository");
    // Line ends may differ after a checkout on Windows; the words may not.
    assert_eq!(
        lines.lines().collect::<Vec<_>>(),
        kept.lines().collect::<Vec<_>>()
    );
}
