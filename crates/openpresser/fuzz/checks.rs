//! What each fuzz target does with one input.
//!
//! Kept apart from the targets so that the same code runs in two places:
//! under the fuzzer (`fuzz_targets/`, nightly compiler, sanitizer), and in
//! the ordinary test `tests/fuzz_inputs.rs`, which replays every saved input
//! on every `cargo test`. A crash the fuzzer finds once is then a test for
//! good.
//!
//! Every function takes any bytes and must return. A panic is a finding.

use std::cell::RefCell;
use std::io::{Cursor, Read, Write};
use std::sync::OnceLock;

use openpresser::block::{compress_block as pack_once, decompress_block as decode_block};
use openpresser::format::crc32;
use openpresser::huffman::{decode_tokens, deserialise_table as read_table};
use openpresser::{
    compress, compress_v1, decompress_with_limits, inspect, verify, verify_with_limits,
    ArchiveReader, ArchiveWriter, BlockKind, CompressOptions, DecodeLimits, Decoder, Encoder,
};

thread_local! {
    /// One encoder and one decoder for every input of a run. They keep
    /// their working memory from one block to the next, so anything left
    /// over from an earlier block that changes a later answer shows up as
    /// a difference from the calls that start fresh each time.
    static KEPT: RefCell<(Encoder, Decoder)> = RefCell::new((Encoder::new(32), Decoder::new()));
}

/// Small, so that a run spends its time on many inputs, not on a few big
/// ones. The fuzzer's own memory limit stands behind these.
const LIMITS: DecodeLimits = DecodeLimits::new(1 << 20, 8 << 20);

/// The three calls that take a whole archive must answer, and agree.
fn whole_archive(archive: &[u8]) {
    let unpacked = decompress_with_limits(archive, &LIMITS);
    let verified = verify_with_limits(archive, &LIMITS);
    let inspected = inspect(archive);

    // `verify` decodes the same blocks and checks the same sums.
    assert_eq!(unpacked.is_ok(), verified.is_ok());

    // The reader takes the archive as a stream, a few bytes at a time, and
    // must give the same bytes or refuse as well.
    let streamed = ArchiveReader::with_limits(archive, &LIMITS).and_then(|mut reader| {
        let mut bytes = Vec::new();
        let mut piece = [0u8; 4096];
        loop {
            match reader.read(&mut piece) {
                Ok(0) => return Ok(bytes),
                Ok(got) => bytes.extend_from_slice(&piece[..got]),
                // Which error it is does not matter here, only that it is one.
                Err(_) => return Err(openpresser::EngineError::InvalidHeader),
            }
        }
    });
    match (&unpacked, &streamed) {
        (Ok(whole), Ok(stream)) => assert!(whole == stream, "the reader gives other bytes"),
        (Err(_), Err(_)) => {}
        _ => panic!(
            "decompress {}, the reader {}",
            if unpacked.is_ok() {
                "accepts"
            } else {
                "refuses"
            },
            if streamed.is_ok() {
                "accepts"
            } else {
                "refuses"
            }
        ),
    }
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

    // The same bytes read as a block of each packed form: the one of
    // format version 1 and the one of version 2.
    let fresh_v1 = decode_block(block, expected);
    let mut fresh_v2 = Vec::new();
    let fresh_v2 = Decoder::new()
        .decompress_block(BlockKind::Packed, block, expected, &mut fresh_v2)
        .map(|()| fresh_v2);
    for bytes in [&fresh_v1, &fresh_v2].into_iter().flatten() {
        // Never more and never fewer bytes than the caller asked for.
        assert_eq!(bytes.len(), expected);
    }

    KEPT.with_borrow_mut(|(_, decoder)| {
        // The decoder that has decoded other blocks before, of both forms,
        // answers as the one that has decoded none.
        let mut out = vec![0xEE; 5];
        let kept = decoder.decompress_block_v1(block, expected, &mut out);
        match (&fresh_v1, &kept) {
            (Ok(bytes), Ok(())) => assert!(*bytes == out, "the kept decoder gives other bytes"),
            (Err(_), Err(_)) => assert!(out.is_empty(), "bytes left after an error"),
            _ => panic!("the kept decoder and a fresh one do not agree (version 1)"),
        }
        let kept = decoder.decompress_block(BlockKind::Packed, block, expected, &mut out);
        match (&fresh_v2, &kept) {
            (Ok(bytes), Ok(())) => assert!(*bytes == out, "the kept decoder gives other bytes"),
            (Err(_), Err(_)) => assert!(out.is_empty(), "bytes left after an error"),
            _ => panic!("the kept decoder and a fresh one do not agree (version 2)"),
        }

        // The same bytes as a block kept plain: right if and only if they
        // are as many as expected, and then they come back as they are.
        let stored = decoder.decompress_block(BlockKind::Stored, block, expected, &mut out);
        assert_eq!(stored.is_ok(), block.len() == expected);
        if stored.is_ok() {
            assert!(out == block);
        }
    });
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
    // Every block has tables of its own to make and to read, so an input
    // cut into many blocks makes a run slow. At most eight blocks.
    //
    // For the largest block size, the default one, how many blocks there
    // are depends on how long an input the fuzzer is allowed to make: this
    // target is run with `-max_len=200000`, which is three blocks, two of
    // them full. With a shorter limit it would never make a full block.
    let plain = &plain[..plain.len().min(block_size * 8)];

    let options = CompressOptions::default()
        .with_block_size(block_size)
        .with_max_depth(max_depth)
        .with_parallel(false);
    let archive = compress(plain, &options).expect("these options are valid");

    let info = inspect(&archive).expect("our own archive has a readable header");
    assert_eq!(info.original_size, plain.len() as u64);
    assert_eq!(info.block_size as usize, block_size);

    let restored = decompress_with_limits(&archive, &DecodeLimits::UNLIMITED)
        .expect("our own archive decodes");
    assert!(restored == plain, "the restored bytes differ");
    // Within the default limits too, which these sizes are far below.
    verify(&archive).expect("our own archive verifies");

    // The writer, given the same bytes in pieces, makes the same archive.
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new()), plain.len() as u64, &options)
        .expect("these options are valid");
    for piece in plain.chunks(1 + choice[1] as usize * 37) {
        writer.write_all(piece).expect("a writer into memory");
    }
    let streamed = writer
        .finish()
        .expect("all the bytes were given")
        .into_inner();
    assert!(streamed == archive, "the writer makes another archive");

    // The same data as an archive of format version 1, which is still
    // written on request and always read.
    let old = compress_v1(plain, &options).expect("these options are valid");
    assert_eq!(inspect(&old).expect("a readable header").version, 1);
    assert_eq!(info.version, 2);
    let restored =
        decompress_with_limits(&old, &DecodeLimits::UNLIMITED).expect("our own archive decodes");
    assert!(restored == plain, "the restored bytes differ (version 1)");

    // One block through the kept encoder and decoder, in both forms.
    let block = &plain[..plain.len().min(block_size)];
    KEPT.with_borrow_mut(|(_, decoder)| {
        // A depth of its own each time, so an encoder made here; the
        // decoder is the kept one.
        let mut encoder = Encoder::new(max_depth);
        let (mut coded, mut back) = (Vec::new(), Vec::new());
        encoder.pack_block_v1(block, &mut coded);
        assert!(
            coded == pack_once(block, &options),
            "pack_block_v1 and block::compress_block differ"
        );
        decoder
            .decompress_block_v1(&coded, block.len(), &mut back)
            .expect("our own block decodes");
        assert!(back == block, "the block came back changed (version 1)");

        // The same encoder again gives the same bytes again.
        encoder.pack_block(block, &mut coded);
        let first = coded.clone();
        encoder.pack_block(block, &mut coded);
        assert!(coded == first, "an encoder used twice gives other bytes");
        decoder
            .decompress_block(BlockKind::Packed, &coded, block.len(), &mut back)
            .expect("our own block decodes");
        assert!(back == block, "the packed block came back changed");

        let kind = encoder.compress_block(block, &mut coded);
        assert!(coded.len() <= block.len() || kind == BlockKind::Packed && block.is_empty());
        if kind == BlockKind::Stored {
            assert!(coded == block);
        } else {
            assert!(coded.len() < block.len());
        }
        decoder
            .decompress_block(kind, &coded, block.len(), &mut back)
            .expect("our own block decodes");
        assert!(back == block, "the block came back changed");
    });
    KEPT.with_borrow_mut(|(encoder, _)| {
        // And the encoder that has coded other blocks, at its own depth,
        // against a fresh one at that depth.
        let (mut coded, mut fresh) = (Vec::new(), Vec::new());
        encoder.pack_block_v1(block, &mut coded);
        let depth_32 = options.clone().with_max_depth(32);
        assert!(
            coded == pack_once(block, &depth_32),
            "the kept encoder gives other bytes (version 1)"
        );
        encoder.pack_block(block, &mut coded);
        Encoder::new(32).pack_block(block, &mut fresh);
        assert!(coded == fresh, "the kept encoder gives other bytes");
    });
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
            let options = CompressOptions::default()
                .with_block_size(block_size)
                .with_max_depth(32)
                .with_parallel(false);
            made.push(compress(plain, &options).expect("valid options"));
        }
        // The same seven in format version 1, after the others: archive
        // `n + 7` is archive `n` in the older form. (An input found before
        // version 2 existed picked among seven archives of version 1; the
        // seeds named `v1-…` are those inputs with seven added to the pick.)
        for (plain, block_size) in [
            (&text[..], 65536),
            (&text[..], 100),
            (&noise[..], 65536),
            (&noise[..], 256),
            (&zeros[..], 1024),
            (&text[..7], 3),
            (&b""[..], 65536),
        ] {
            let options = CompressOptions::default()
                .with_block_size(block_size)
                .with_max_depth(32)
                .with_parallel(false);
            made.push(compress_v1(plain, &options).expect("valid options"));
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
