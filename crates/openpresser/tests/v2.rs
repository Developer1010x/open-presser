//! Format version 2, given input made to break it.
//!
//! `tests/hostile.rs` does this for the reader of version 1, which every
//! build keeps. Here the blocks are in the form of version 2, written by
//! hand, each wrong in one way. Every one must be refused with an error:
//! no panic, no bytes handed back.

use openpresser::format::{crc32, write_header, BlockEntry, PpmoHeader, VERSION_1, VERSION_2};
use openpresser::huffman::{BitWriter, HuffmanTable};
use openpresser::{
    compress, compress_v1, decompress_with_limits, inspect, verify, ArchiveReader, BlockKind,
    CompressOptions, DecodeLimits, Decoder, EngineError,
};
use std::io::Read;

/// The end symbol, the first length slot (a copy of 3 bytes) and the last
/// (258 bytes) among the literal/length symbols.
const END: usize = 256;
const COPY_3: usize = 257;
const COPY_258: usize = 285;

/// A packed block written by hand.
///
/// `lit` and `dist` are `(symbol, code length)` for the two tables; the
/// codes are handed out as the format says (shorter first, then by symbol).
/// `write` puts the bits: it is given a function that writes the code of a
/// literal/length symbol, one for a distance symbol, and the writer itself
/// for extra bits.
struct Block {
    lit: Vec<(usize, u8)>,
    dist: Vec<(usize, u8)>,
}

type Code<'a> = &'a dyn Fn(&mut BitWriter, usize);

impl Block {
    fn tables(&self) -> Vec<u8> {
        let mut out = vec![0u8; 40];
        for &(symbol, _) in &self.lit {
            out[symbol / 8] |= 1 << (symbol % 8);
        }
        for &(symbol, _) in &self.dist {
            out[36 + symbol / 8] |= 1 << (symbol % 8);
        }
        let (mut lit, mut dist) = (self.lit.clone(), self.dist.clone());
        lit.sort();
        dist.sort();
        let lengths: Vec<u8> = lit.iter().chain(&dist).map(|&(_, length)| length).collect();
        for pair in lengths.chunks(2) {
            out.push(pair[0] << 4 | pair.get(1).copied().unwrap_or(0));
        }
        out
    }

    fn table(symbols: &[(usize, u8)], alphabet: usize) -> HuffmanTable {
        let mut lengths = vec![0u8; alphabet];
        for &(symbol, length) in symbols {
            lengths[symbol] = length;
        }
        HuffmanTable::from_lengths(&lengths)
    }

    fn with(&self, write: impl FnOnce(&mut BitWriter, Code, Code)) -> Vec<u8> {
        let (lit, dist) = (Self::table(&self.lit, 286), Self::table(&self.dist, 30));
        let mut bits = BitWriter::new();
        write(
            &mut bits,
            &|bits, symbol| {
                let (code, length) = lit.encode_symbol(symbol as u16);
                bits.write_bits(code, length);
            },
            &|bits, symbol| {
                let (code, length) = dist.encode_symbol(symbol as u16);
                bits.write_bits(code, length);
            },
        );
        let mut out = self.tables();
        out.extend_from_slice(&bits.finish());
        out
    }
}

/// `a`, `b`, the end, and a copy of 3 bytes, with two distance slots.
fn small() -> Block {
    Block {
        lit: vec![
            (b'a' as usize, 2),
            (b'b' as usize, 2),
            (END, 2),
            (COPY_3, 2),
        ],
        dist: vec![(0, 1), (1, 1)],
    }
}

fn unpack(block: &[u8], expected: usize) -> Result<Vec<u8>, EngineError> {
    // Bytes in the buffer before: none may be left after an error.
    let mut out = vec![0xEE; 7];
    let done = Decoder::new().decompress_block(BlockKind::Packed, block, expected, &mut out);
    match done {
        Ok(()) => Ok(out),
        Err(error) => {
            assert!(out.is_empty(), "bytes left after {error:?}");
            Err(error)
        }
    }
}

fn refused(block: &[u8], expected: usize) -> EngineError {
    unpack(block, expected).expect_err("hostile input was accepted")
}

/// The helpers build what the decoder accepts, so a refusal below is about
/// the one thing each test changed.
#[test]
fn a_block_written_by_hand_decodes() {
    // "ab", then 3 bytes from 2 back, then 3 bytes from 1 back.
    let block = small().with(|bits, lit, dist| {
        lit(bits, b'a' as usize);
        lit(bits, b'b' as usize);
        lit(bits, COPY_3);
        dist(bits, 1);
        lit(bits, COPY_3);
        dist(bits, 0);
        lit(bits, END);
    });
    assert_eq!(unpack(&block, 8).unwrap(), b"ababaaaa");

    // No copy at all: no distance table is needed.
    let only = Block {
        lit: vec![(b'x' as usize, 1), (END, 1)],
        dist: vec![],
    };
    let block = only.with(|bits, lit, _| {
        lit(bits, b'x' as usize);
        lit(bits, b'x' as usize);
        lit(bits, END);
    });
    assert_eq!(unpack(&block, 2).unwrap(), b"xx");

    // Nothing but the end: an empty block.
    let nothing = Block {
        lit: vec![(END, 1)],
        dist: vec![],
    };
    let block = nothing.with(|bits, lit, _| lit(bits, END));
    assert_eq!(unpack(&block, 0).unwrap(), b"");

    // The longest copy, from one byte back: a run of 259.
    let run = Block {
        lit: vec![(0, 2), (END, 2), (COPY_258, 1)],
        dist: vec![(0, 1)],
    };
    let block = run.with(|bits, lit, dist| {
        lit(bits, 0);
        lit(bits, COPY_258);
        dist(bits, 0);
        lit(bits, END);
    });
    assert_eq!(unpack(&block, 259).unwrap(), vec![0u8; 259]);
}

#[test]
fn tables_that_are_cut_short_are_refused() {
    let block = small().with(|bits, lit, _| lit(bits, END));
    // 40 bytes of maps and 3 of code lengths, then the bits.
    for cut in 0..43 {
        assert!(matches!(refused(&block[..cut], 0), EngineError::Truncated));
    }
    assert!(unpack(&block, 0).is_ok());
}

/// The two maps have two bits each past their last symbol. A bit set there
/// is refused for itself.
///
/// The tables here have three codes: three half bytes and one left over,
/// which is nought. A bit more in a map makes the count four, so that half
/// byte would be taken as the last code length's neighbour and nothing
/// else would be wrong with the block: only the check on those bits is
/// left to refuse it.
#[test]
fn a_symbol_that_does_not_exist_is_refused() {
    let three = Block {
        lit: vec![(b'a' as usize, 2), (b'b' as usize, 2), (END, 1)],
        dist: vec![],
    };
    let good = three.with(|bits, lit, _| lit(bits, END));
    assert!(unpack(&good, 0).is_ok());
    // Literal/length symbols 286 and 287, distance symbols 30 and 31.
    for (byte, bit) in [(35, 6), (35, 7), (39, 6), (39, 7)] {
        let mut block = good.clone();
        block[byte] |= 1 << bit;
        assert!(matches!(refused(&block, 0), EngineError::InvalidTable));
    }
}

/// A symbol that is marked as having a code, with a code length of nought.
///
/// Among several codes a nought is refused anyway, for taking all the room
/// there is. Alone in its table it takes exactly all the room, and only the
/// check on the length itself refuses it: a distance table of one code of
/// no bits.
#[test]
fn a_code_length_of_nought_is_refused() {
    let alone = Block {
        lit: vec![(END, 1)],
        dist: vec![(0, 0)],
    };
    let mut block = alone.tables();
    block.push(0x00); // the end symbol
    assert!(matches!(refused(&block, 0), EngineError::InvalidTable));

    // And among several.
    let mut block = small().with(|bits, lit, _| lit(bits, END));
    // The first code length, of `a`.
    block[40] &= 0x0F;
    assert!(matches!(refused(&block, 0), EngineError::InvalidTable));
}

#[test]
fn more_codes_than_their_lengths_have_room_for_are_refused() {
    // Three codes of one bit among the literals.
    let lit = Block {
        lit: vec![(b'a' as usize, 1), (b'b' as usize, 1), (END, 1)],
        dist: vec![],
    };
    assert!(matches!(
        refused(&lit.tables(), 0),
        EngineError::InvalidTable
    ));
    // The same among the distances.
    let dist = Block {
        lit: vec![(END, 1)],
        dist: vec![(0, 1), (1, 1), (2, 1)],
    };
    assert!(matches!(
        refused(&dist.tables(), 0),
        EngineError::InvalidTable
    ));
}

#[test]
fn a_table_without_the_end_symbol_is_refused() {
    let block = Block {
        lit: vec![(b'a' as usize, 1), (b'b' as usize, 1)],
        dist: vec![],
    };
    let mut bytes = block.tables();
    bytes.extend_from_slice(&[0; 4]);
    assert!(matches!(refused(&bytes, 4), EngineError::InvalidTable));
}

#[test]
fn a_half_byte_left_over_must_be_nought() {
    // Three codes: three half bytes, and one left over.
    let odd = Block {
        lit: vec![(b'a' as usize, 2), (b'b' as usize, 2), (END, 1)],
        dist: vec![],
    };
    let good = odd.with(|bits, lit, _| lit(bits, END));
    assert!(unpack(&good, 0).is_ok());
    let mut block = good.clone();
    block[41] |= 0x05;
    assert!(matches!(refused(&block, 0), EngineError::InvalidTable));
}

#[test]
fn a_copy_from_before_the_block_is_refused() {
    // The first token is a copy: there is nothing to copy from.
    let block = small().with(|bits, lit, dist| {
        lit(bits, COPY_3);
        dist(bits, 0);
        lit(bits, END);
    });
    assert!(matches!(refused(&block, 3), EngineError::InvalidMatch));

    // One byte made, and a copy from two back.
    let block = small().with(|bits, lit, dist| {
        lit(bits, b'a' as usize);
        lit(bits, COPY_3);
        dist(bits, 1);
        lit(bits, END);
    });
    assert!(matches!(refused(&block, 4), EngineError::InvalidMatch));
}

#[test]
fn a_copy_with_no_distance_table_is_refused() {
    let block = Block {
        lit: vec![(b'a' as usize, 2), (END, 2), (COPY_3, 1)],
        dist: vec![],
    };
    let bytes = block.with(|bits, lit, _| {
        lit(bits, b'a' as usize);
        lit(bits, COPY_3);
        bits.write_bits(0, 8);
        lit(bits, END);
    });
    assert!(matches!(refused(&bytes, 4), EngineError::InvalidCode));
}

#[test]
fn bits_that_no_code_has_are_refused() {
    // One code of two bits, `00`, for the end. The bits start with `11`.
    let block = Block {
        lit: vec![(END, 2)],
        dist: vec![],
    };
    let mut bytes = block.tables();
    bytes.push(0xC0);
    assert!(matches!(refused(&bytes, 0), EngineError::InvalidCode));
}

#[test]
fn a_block_of_another_length_than_it_says_is_refused() {
    let block = small().with(|bits, lit, dist| {
        lit(bits, b'a' as usize);
        lit(bits, b'b' as usize);
        lit(bits, COPY_3);
        dist(bits, 1);
        lit(bits, END);
    });
    assert_eq!(unpack(&block, 5).unwrap(), b"ababa");
    // One byte expected too few: the copy would go past the end. Two too
    // few: so would... each length but the right one is refused.
    for expected in [0, 1, 2, 3, 4, 6, 7, 1000] {
        assert!(matches!(
            refused(&block, expected),
            EngineError::LengthMismatch
        ));
    }
}

#[test]
fn bits_that_stop_before_the_end_symbol_are_refused() {
    let whole = small().with(|bits, lit, dist| {
        for _ in 0..20 {
            lit(bits, b'a' as usize);
            lit(bits, COPY_3);
            dist(bits, 0);
        }
        lit(bits, END);
    });
    assert_eq!(unpack(&whole, 80).unwrap(), vec![b'a'; 80]);
    // Cut anywhere after the tables, the block is never taken as whole.
    for cut in 43..whole.len() {
        refused(&whole[..cut], 80);
    }

    // The end symbol missing, the bits used up exactly.
    let open = small().with(|bits, lit, _| {
        for _ in 0..4 {
            lit(bits, b'a' as usize);
        }
    });
    assert!(matches!(refused(&open, 4), EngineError::Truncated));
}

#[test]
fn bytes_after_the_end_symbol_are_refused() {
    let mut block = small().with(|bits, lit, _| {
        lit(bits, b'a' as usize);
        lit(bits, END);
    });
    assert!(unpack(&block, 1).is_ok());
    block.push(0);
    assert!(matches!(refused(&block, 1), EngineError::TrailingData));
    // The end symbol as the last bit of a byte, and one byte more: exactly
    // eight bits left.
    let two = Block {
        lit: vec![(b'a' as usize, 1), (END, 1)],
        dist: vec![],
    };
    let mut block = two.with(|bits, lit, _| {
        for _ in 0..7 {
            lit(bits, b'a' as usize);
        }
        lit(bits, END);
    });
    assert_eq!(block.len(), 40 + 1 + 1);
    assert_eq!(unpack(&block, 7).unwrap(), b"aaaaaaa");
    block.push(0);
    assert!(matches!(refused(&block, 7), EngineError::TrailingData));
}

// ── whole archives ─────────────────────────────────────────────────────

fn options() -> CompressOptions {
    CompressOptions {
        parallel: false,
        ..Default::default()
    }
}

fn text() -> Vec<u8> {
    b"the cat and the dog and the cat and the bird. ".repeat(40)
}

/// Bytes with nothing in them to find.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect()
}

/// A one-block archive of version 2 around `block` (kind byte and all).
fn archive_around(block: &[u8], plain: &[u8]) -> Vec<u8> {
    let header = PpmoHeader {
        version: VERSION_2,
        flags: 0,
        block_count: 1,
        original_size: plain.len() as u64,
        block_size: 65536,
    };
    let entry = BlockEntry {
        compressed_len: block.len() as u32,
        uncompressed_len: plain.len() as u32,
        crc32: crc32(plain),
    };
    let mut archive = write_header(&header, &[entry]);
    archive.extend_from_slice(block);
    archive
}

/// What both ways in say about `archive`: they must agree.
fn both(archive: &[u8]) -> Result<Vec<u8>, EngineError> {
    let whole = decompress_with_limits(archive, &DecodeLimits::UNLIMITED);
    let mut streamed = Vec::new();
    let reader = ArchiveReader::with_limits(archive, &DecodeLimits::UNLIMITED)
        .and_then(|mut reader| {
            reader.read_to_end(&mut streamed).map_err(|error| {
                match error.into_inner().map(|inner| inner.downcast()) {
                    Some(Ok(inner)) => *inner,
                    _ => panic!("an error with no EngineError inside"),
                }
            })
        })
        .map(|_| streamed);
    match (&whole, &reader) {
        (Ok(a), Ok(b)) => assert!(a == b),
        (Err(_), Err(_)) => {}
        _ => panic!("the two ways in do not agree: {whole:?} and {reader:?}"),
    }
    whole
}

#[test]
fn both_versions_are_written_and_read() {
    let plain = text();
    let new = compress(&plain, &options()).unwrap();
    let old = compress_v1(&plain, &options()).unwrap();
    assert_eq!((new[4], old[4]), (VERSION_2, VERSION_1));
    assert_eq!(inspect(&new).unwrap().version, 2);
    assert_eq!(inspect(&old).unwrap().version, 1);
    assert!(new.len() < old.len());
    for archive in [&new, &old] {
        assert!(both(archive).unwrap() == plain);
        verify(archive).unwrap();
    }
}

#[test]
fn a_version_nobody_knows_is_refused() {
    for version in [0u8, 3, 0xFF] {
        let mut archive = compress(&text(), &options()).unwrap();
        archive[4] = version;
        let sum = crc32(&archive[..22]);
        archive[22..26].copy_from_slice(&sum.to_le_bytes());
        assert!(matches!(
            both(&archive),
            Err(EngineError::UnsupportedVersion)
        ));
        assert!(matches!(
            inspect(&archive),
            Err(EngineError::UnsupportedVersion)
        ));
    }
}

/// Data that does not compress is kept as it is: one byte for each block
/// is all it costs.
#[test]
fn what_does_not_compress_grows_by_a_byte_a_block() {
    let plain = noise(200_000);
    let archive = compress(&plain, &options()).unwrap();
    let blocks = plain.len().div_ceil(65536);
    assert_eq!(archive.len(), 26 + blocks * 12 + blocks + plain.len());
    assert!(both(&archive).unwrap() == plain);

    // A block of one byte, and the empty input.
    let one = compress(b"x", &options()).unwrap();
    assert_eq!(one.len(), 26 + 12 + 1 + 1);
    assert_eq!(both(&one).unwrap(), b"x");
    let none = compress(b"", &options()).unwrap();
    assert_eq!(none.len(), 26);
    assert_eq!(both(&none).unwrap(), b"");
}

#[test]
fn a_block_of_a_kind_nobody_knows_is_refused() {
    let plain = b"abcdefgh";
    let mut block = vec![0u8];
    block.extend_from_slice(plain);
    assert_eq!(both(&archive_around(&block, plain)).unwrap(), plain);

    for kind in [2u8, 3, 0x80, 0xFF] {
        block[0] = kind;
        assert!(matches!(
            both(&archive_around(&block, plain)),
            Err(EngineError::InvalidHeader)
        ));
    }
}

#[test]
fn a_block_kept_as_it_is_must_be_as_long_as_it_says() {
    let plain = b"abcdefgh";
    // One byte too few: kind 0 and seven bytes, for a block of eight.
    let short = archive_around(&[0, 1, 2, 3, 4, 5, 6, 7], plain);
    assert!(matches!(both(&short), Err(EngineError::LengthMismatch)));
    // The right length and other bytes: the checksum says so.
    let other = archive_around(&[0, 1, 2, 3, 4, 5, 6, 7, 8], plain);
    assert!(matches!(both(&other), Err(EngineError::ChecksumMismatch)));
}

/// The directory says how many bytes each block takes. In version 2 that
/// is at least the byte for its kind, and at most that byte and the block
/// as it is: anything else is refused from the directory, before a byte of
/// the block is looked at.
#[test]
fn a_block_that_takes_no_bytes_or_too_many_is_refused() {
    let plain = b"abcdefgh";
    assert!(matches!(
        both(&archive_around(&[], plain)),
        Err(EngineError::InvalidHeader)
    ));
    // Kind 0 and nine bytes is one too many for a block of eight.
    let long = archive_around(&[0; 10], plain);
    assert!(matches!(both(&long), Err(EngineError::InvalidHeader)));

    // A packed block that is not shorter than its data: the same.
    let packed = Block {
        lit: vec![(b'x' as usize, 1), (END, 1)],
        dist: vec![],
    }
    .with(|bits, lit, _| {
        lit(bits, b'x' as usize);
        lit(bits, END);
    });
    let mut block = vec![1u8];
    block.extend_from_slice(&packed);
    assert!(matches!(
        both(&archive_around(&block, b"x")),
        Err(EngineError::InvalidHeader)
    ));
}

/// A packed block is shorter than its data, or it would have been kept as
/// it is. One that is exactly as long is refused; one byte shorter is read.
#[test]
fn a_packed_block_as_long_as_its_data_is_refused() {
    let two = Block {
        lit: vec![(b'a' as usize, 1), (END, 1)],
        dist: vec![],
    };
    let packed_of = |count: usize| {
        let mut block = vec![1u8];
        block.extend_from_slice(&two.with(|bits, lit, _| {
            for _ in 0..count {
                lit(bits, b'a' as usize);
            }
            lit(bits, END);
        }));
        block
    };

    // 48 bytes: 41 of tables and 49 bits, which is 48 bytes packed.
    let block = packed_of(48);
    assert_eq!(block.len() - 1, 48);
    assert!(matches!(
        both(&archive_around(&block, &[b'a'; 48])),
        Err(EngineError::InvalidHeader)
    ));
    // 49 bytes: 50 bits, still 48 bytes packed, one fewer than the data.
    let block = packed_of(49);
    assert_eq!(block.len() - 1, 48);
    assert_eq!(
        both(&archive_around(&block, &[b'a'; 49])).unwrap(),
        [b'a'; 49]
    );
}

/// The compressor keeps a block as it is exactly when packing does not
/// make it shorter, so that what it writes is never refused by the rule
/// above. Every length of a run of one byte, across the length at which
/// packing starts to pay.
#[test]
fn the_compressor_keeps_a_block_when_packing_does_not_shorten_it() {
    let mut kinds = [0usize; 2];
    for len in 1..=120usize {
        let plain = vec![b'a'; len];
        let archive = compress(&plain, &options()).unwrap();
        // 26 bytes of header, 12 of directory, then the block.
        let block = &archive[38..];
        match block[0] {
            0 => assert_eq!(block.len(), len + 1),
            1 => assert!(
                block.len() - 1 < len,
                "a packed block of {len} bytes not shorter"
            ),
            other => panic!("kind {other}"),
        }
        kinds[block[0] as usize] += 1;
        assert!(both(&archive).unwrap() == plain);
    }
    // Both kinds occurred: the lengths tried do cross the border.
    assert!(kinds[0] > 0 && kinds[1] > 0, "{kinds:?}");
}

/// A packed block written by hand, inside an archive.
#[test]
fn a_packed_block_written_by_hand_is_read_from_an_archive() {
    let plain = vec![b'a'; 100];
    let packed = Block {
        lit: vec![(b'a' as usize, 2), (END, 2), (COPY_3, 1)],
        dist: vec![(0, 1)],
    }
    .with(|bits, lit, dist| {
        lit(bits, b'a' as usize);
        for _ in 0..33 {
            lit(bits, COPY_3);
            dist(bits, 0);
        }
        lit(bits, END);
    });
    let mut block = vec![1u8];
    block.extend_from_slice(&packed);
    assert!(block.len() < plain.len());
    assert!(both(&archive_around(&block, &plain)).unwrap() == plain);
}

/// No cut and no changed byte of a version 2 archive makes a reader fall
/// over, and none makes it hand back other bytes than went in.
#[test]
fn no_cut_and_no_changed_byte_makes_a_reader_fall_over() {
    let plain = text();
    let mut mixed = plain.clone();
    mixed.extend_from_slice(&noise(300));
    for (plain, block_size) in [(&plain, 65536), (&mixed, 512)] {
        let archive = compress(
            plain,
            &CompressOptions {
                block_size,
                ..options()
            },
        )
        .unwrap();

        for cut in 0..archive.len() {
            assert!(both(&archive[..cut]).is_err());
            let _ = inspect(&archive[..cut]);
        }
        for at in 0..archive.len() {
            for change in [0x01u8, 0x80, 0xFF] {
                let mut bad = archive.clone();
                bad[at] ^= change;
                if let Ok(out) = both(&bad) {
                    // A change the checks cannot see must not change the
                    // result.
                    assert!(
                        out == **plain,
                        "byte {at} changed, and other bytes came back"
                    );
                }
                // With the header's checksum made to fit the change.
                if at < 22 {
                    let sum = crc32(&bad[..22]);
                    bad[22..26].copy_from_slice(&sum.to_le_bytes());
                    if let Ok(out) = both(&bad) {
                        assert!(out == **plain);
                    }
                    let _ = inspect(&bad);
                }
            }
        }
    }
}

#[test]
fn an_unknown_flag_bit_is_refused_in_version_2() {
    let archive = compress(&text(), &options()).unwrap();
    for bad in [0x02u8, 0x80, 0xFE] {
        let mut hdr = archive.clone();
        hdr[5] = bad;
        let sum = crc32(&hdr[..22]);
        hdr[22..26].copy_from_slice(&sum.to_le_bytes());
        assert!(
            matches!(both(&hdr), Err(EngineError::InvalidHeader)),
            "flag {bad:#x} was accepted on v2"
        );
    }
    // The parallel flag bit on its own is still accepted.
    let mut ok = archive.clone();
    ok[5] = 0x01;
    let sum = crc32(&ok[..22]);
    ok[22..26].copy_from_slice(&sum.to_le_bytes());
    assert!(both(&ok).unwrap() == text());
    // Version 1 archives are read as before: no flag bit is checked.
    let mut v1 = compress_v1(&text(), &options()).unwrap();
    v1[5] = 0xFE;
    let sum = crc32(&v1[..22]);
    v1[22..26].copy_from_slice(&sum.to_le_bytes());
    assert!(both(&v1).unwrap() == text());
}

#[test]
fn non_zero_padding_after_the_end_symbol_is_refused() {
    // One literal `a`, then the end symbol, each code one bit. Two codes
    // sorted by (length, symbol) give `a` the code 0 and END the code 1,
    // written most significant bit first: the bitstream is `0b01`, padded
    // to `0b0100_0000`. Any padding bit set must be refused, else the same
    // bytes could be written more than one way.
    let two = Block {
        lit: vec![(b'a' as usize, 1), (END, 1)],
        dist: vec![],
    };
    let block = two.with(|bits, lit, _| {
        lit(bits, b'a' as usize);
        lit(bits, END);
    });
    assert_eq!(*block.last().unwrap(), 0b0100_0000);
    assert_eq!(unpack(&block, 1).unwrap(), b"a");
    for bit in 0..6 {
        let mut dirty = block.clone();
        *dirty.last_mut().unwrap() |= 1 << bit;
        assert!(
            matches!(refused(&dirty, 1), EngineError::TrailingData),
            "padding bit {bit} was accepted"
        );
    }
}
