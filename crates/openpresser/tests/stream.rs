//! Archives through streams: the same bytes and the same answers as the
//! calls that take a whole input.

use std::io::{Cursor, Read, Seek, SeekFrom, Write};

use openpresser::format::{crc32, write_header, BlockEntry, PpmoHeader};
use openpresser::{
    compress, compress_stream, decompress, decompress_stream, decompress_with_limits,
    verify_with_limits, ArchiveReader, ArchiveWriter, CompressOptions, DecodeLimits, EngineError,
};

fn options(block_size: usize) -> CompressOptions {
    CompressOptions {
        block_size,
        max_depth: 32,
        parallel: false,
    }
}

fn text(len: usize) -> Vec<u8> {
    b"the cat and the dog and the cat and the bird, and the fish. "
        .iter()
        .copied()
        .cycle()
        .take(len)
        .collect()
}

fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    (0..len)
        .map(|_| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
        })
        .collect()
}

/// The archive a writer makes of `plain`, given in pieces of `piece` bytes.
fn written(plain: &[u8], block_size: usize, piece: usize) -> Vec<u8> {
    let mut writer = ArchiveWriter::new(
        Cursor::new(Vec::new()),
        plain.len() as u64,
        &options(block_size),
    )
    .unwrap();
    for part in plain.chunks(piece.max(1)) {
        writer.write_all(part).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// What a reader gives for `archive`, asked for `piece` bytes at a time.
fn read_back(archive: &[u8], piece: usize) -> Result<Vec<u8>, EngineError> {
    let mut reader = ArchiveReader::with_limits(archive, &DecodeLimits::UNLIMITED)?;
    let mut out = Vec::new();
    let mut buffer = vec![0u8; piece];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(out),
            Ok(got) => out.extend_from_slice(&buffer[..got]),
            Err(error) => {
                return Err(match error.into_inner().map(|inner| inner.downcast()) {
                    Some(Ok(inner)) => *inner,
                    _ => panic!("an error with no EngineError inside"),
                })
            }
        }
    }
}

#[test]
fn a_writer_makes_the_bytes_compress_makes() {
    for (plain, block_size) in [
        (Vec::new(), 65536),
        (b"X".to_vec(), 65536),
        (text(7000), 65536),
        (text(7000), 1000),
        (text(7000), 7000),
        (text(7001), 7000),
        (noise(3000), 256),
        (vec![0u8; 5000], 1024),
        (text(40), 1),
        (text(140_000), 65536),
    ] {
        let whole = compress(&plain, &options(block_size)).unwrap();
        for piece in [1, 7, 4096, 1 << 20] {
            if piece == 1 && plain.len() > 10_000 {
                continue;
            }
            assert!(
                written(&plain, block_size, piece) == whole,
                "{} bytes, blocks of {block_size}, pieces of {piece}",
                plain.len()
            );
        }
        // And both readers give the plain bytes back, asked in any pieces.
        for piece in [1, 13, 1 << 16] {
            if piece == 1 && plain.len() > 10_000 {
                continue;
            }
            assert!(read_back(&whole, piece).unwrap() == plain);
        }

        let mut by_call = Cursor::new(Vec::new());
        let length = compress_stream(
            &plain[..],
            plain.len() as u64,
            &mut by_call,
            &options(block_size),
        )
        .unwrap();
        assert!(by_call.get_ref() == &whole);
        assert_eq!(length, whole.len() as u64);

        let mut out = Vec::new();
        let info = decompress_stream(&whole[..], &mut out, &DecodeLimits::UNLIMITED).unwrap();
        assert!(out == plain);
        assert_eq!(info.original_size, plain.len() as u64);
        assert_eq!(info.compressed_size, whole.len() as u64);
        assert_eq!(info.block_count as usize, plain.len().div_ceil(block_size));
    }
}

/// The reader reads what was made before the codec was rebuilt.
#[test]
fn a_reader_reads_the_kept_archives() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/golden");
    let Ok(entries) = std::fs::read_dir(folder) else {
        eprintln!("skipping: testdata/golden is outside the packaged crate");
        return;
    };
    let mut read = 0;
    for entry in entries {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "ppmo") {
            continue;
        }
        let archive = std::fs::read(&path).unwrap();
        let whole = decompress_with_limits(&archive, &DecodeLimits::UNLIMITED).unwrap();
        assert!(
            read_back(&archive, 1000).unwrap() == whole,
            "{}",
            path.display()
        );
        read += 1;
    }
    assert!(read >= 40, "only {read} archives found");
}

/// An archive can start anywhere in its output, and the writer leaves the
/// output standing at the archive's end.
#[test]
fn an_archive_can_start_in_the_middle_of_its_output() {
    let plain = text(9000);
    let mut output = Cursor::new(b"something in front".to_vec());
    output.seek(SeekFrom::End(0)).unwrap();
    let mut writer = ArchiveWriter::new(output, plain.len() as u64, &options(4096)).unwrap();
    writer.write_all(&plain).unwrap();
    let mut output = writer.finish().unwrap();
    let end = output.stream_position().unwrap();
    output.write_all(b"something behind").unwrap();

    let bytes = output.into_inner();
    let archive = &bytes[18..end as usize];
    assert!(archive == compress(&plain, &options(4096)).unwrap());
    assert_eq!(&bytes[..18], b"something in front");
    assert_eq!(&bytes[end as usize..], b"something behind");
}

#[test]
fn a_writer_holds_the_caller_to_the_length_given() {
    // Too few bytes.
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new()), 10, &options(4)).unwrap();
    writer.write_all(b"123456789").unwrap();
    assert!(matches!(writer.finish(), Err(EngineError::LengthMismatch)));

    // Too many: what fits is taken, the rest is refused.
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new()), 10, &options(4)).unwrap();
    assert_eq!(writer.write(b"1234567890abc").unwrap(), 4);
    writer.write_all(b"567890").unwrap();
    let error = writer.write(b"a").unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(writer.finish().unwrap().into_inner() == compress(b"1234567890", &options(4)).unwrap());

    for (input, length) in [(&b"12345"[..], 6u64), (&b"12345"[..], 4)] {
        let result = compress_stream(input, length, Cursor::new(Vec::new()), &options(4));
        assert!(
            matches!(result, Err(EngineError::LengthMismatch)),
            "{length}"
        );
    }

    // The options `compress` refuses.
    assert!(matches!(
        ArchiveWriter::new(Cursor::new(Vec::new()), 10, &options(0)),
        Err(EngineError::InvalidOptions)
    ));
    #[cfg(target_pointer_width = "64")]
    assert!(matches!(
        ArchiveWriter::new(Cursor::new(Vec::new()), 10, &options(1 << 32)),
        Err(EngineError::InvalidOptions)
    ));
    // More blocks than 32 bits count.
    assert!(matches!(
        ArchiveWriter::new(Cursor::new(Vec::new()), 1 << 33, &options(1)),
        Err(EngineError::InvalidOptions)
    ));
}

/// Every cut and every changed byte of an archive: the reader and
/// `decompress` give the same bytes, or both refuse. Neither panics.
#[test]
fn the_reader_and_decompress_agree_on_damaged_archives() {
    let plain = text(700);
    for block_size in [65536, 100] {
        let archive = compress(&plain, &options(block_size)).unwrap();
        let both = |bad: &[u8], what: &str| {
            let whole = decompress_with_limits(bad, &DecodeLimits::UNLIMITED);
            let stream = read_back(bad, 97);
            match (&whole, &stream) {
                (Ok(a), Ok(b)) => assert!(a == b, "{what}: different bytes"),
                (Err(_), Err(_)) => {}
                _ => panic!(
                    "{what}: decompress {:?}, reader {:?}",
                    whole.as_ref().map(Vec::len),
                    stream.as_ref().map(Vec::len)
                ),
            }
        };
        for cut in 0..archive.len() {
            both(&archive[..cut], &format!("cut at {cut}"));
        }
        for at in 0..archive.len() {
            for change in [0x01u8, 0x80, 0xFF] {
                let mut bad = archive.clone();
                bad[at] ^= change;
                both(&bad, &format!("byte {at}"));
                if at < 22 {
                    let sum = crc32(&bad[..22]);
                    bad[22..26].copy_from_slice(&sum.to_le_bytes());
                    both(&bad, &format!("header byte {at}, checksum made to fit"));
                }
            }
        }
        let mut longer = archive.clone();
        longer.push(0);
        assert!(matches!(
            read_back(&longer, 64),
            Err(EngineError::TrailingData)
        ));
        assert!(matches!(
            read_back(&archive[..archive.len() - 1], 64),
            Err(EngineError::Truncated)
        ));
    }
}

/// An input that never ends, and counts what is read from it.
struct Endless {
    start: Vec<u8>,
    read: usize,
}

impl Read for Endless {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        for byte in buf.iter_mut() {
            // After the start: directory entries that would pass every
            // check, one block of one byte after another, for ever.
            *byte = match self.start.get(self.read) {
                Some(&byte) => byte,
                None => [1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0][(self.read - self.start.len()) % 12],
            };
            self.read += 1;
        }
        Ok(buf.len())
    }
}

/// A header that announces four thousand million blocks of one byte, on a
/// stream that would go on sending their directory for ever. The limits
/// refuse it after the 26 bytes of the header, before any of that
/// directory is read or kept.
#[test]
fn a_directory_without_end_is_refused_from_the_header() {
    let header = PpmoHeader {
        version: openpresser::format::VERSION,
        flags: 0,
        block_count: u32::MAX,
        original_size: u32::MAX as u64,
        block_size: 1,
    };
    let mut input = Endless {
        start: write_header(&header, &[]),
        read: 0,
    };
    let limits = DecodeLimits::new(1 << 20, u64::MAX).with_max_blocks(1000);
    assert!(matches!(
        ArchiveReader::with_limits(&mut input, &limits),
        Err(EngineError::LimitExceeded)
    ));
    assert_eq!(input.read, 26);

    // One block more than the limit is refused, exactly the limit is not.
    let plain = text(1001);
    let archive = compress(&plain, &options(1)).unwrap();
    assert!(matches!(
        ArchiveReader::with_limits(&archive[..], &limits),
        Err(EngineError::LimitExceeded)
    ));
    assert!(matches!(
        decompress_with_limits(&archive, &limits),
        Err(EngineError::LimitExceeded)
    ));
    let archive = compress(&plain[..1000], &options(1)).unwrap();
    assert!(ArchiveReader::with_limits(&archive[..], &limits).is_ok());
    assert!(decompress_with_limits(&archive, &limits).is_ok());
}

/// A directory entry that says its block takes more bytes than a block of
/// that length can: refused from the directory, on both ways in, without
/// those bytes being read.
#[test]
fn a_block_stored_in_more_bytes_than_it_can_take_is_refused() {
    let header = PpmoHeader {
        version: openpresser::format::VERSION,
        flags: 0,
        block_count: 1,
        original_size: 10,
        block_size: 65536,
    };
    let entry = BlockEntry {
        compressed_len: 100_000,
        uncompressed_len: 10,
        crc32: 0,
    };
    let mut archive = write_header(&header, &[entry]);
    archive.resize(archive.len() + 100_000, 0);
    assert!(matches!(
        decompress_with_limits(&archive, &DecodeLimits::UNLIMITED),
        Err(EngineError::InvalidHeader)
    ));
    let mut input = Endless {
        start: archive[..38].to_vec(),
        read: 0,
    };
    assert!(matches!(
        ArchiveReader::with_limits(&mut input, &DecodeLimits::UNLIMITED),
        Err(EngineError::InvalidHeader)
    ));
    assert_eq!(input.read, 38);
}

/// After an error, a reader goes on giving errors: it never hands out
/// bytes of a block it could not check, nor pretends the archive ended.
#[test]
fn a_reader_that_failed_stays_failed() {
    let plain = text(3000);
    let mut archive = compress(&plain, &options(1000)).unwrap();
    let last = archive.len() - 1;
    archive[last] ^= 0xFF;
    let mut reader = ArchiveReader::new(&archive[..]).unwrap();
    let mut out = Vec::new();
    let error = reader.read_to_end(&mut out).unwrap_err();
    assert!(error
        .get_ref()
        .is_some_and(|inner| inner.is::<EngineError>()));
    // The two good blocks came out; nothing of the bad one did.
    assert!(out == plain[..2000]);
    let mut buffer = [0u8; 16];
    assert!(reader.read(&mut buffer).is_err());
    assert!(reader.read(&mut buffer).is_err());
}

/// A connection that carries more than the archive: a reader told to stop
/// at the archive's end reads exactly its bytes, and leaves the rest.
#[test]
fn a_reader_can_stop_where_the_archive_ends() {
    let plain = text(5000);
    let archive = compress(&plain, &options(1000)).unwrap();

    // An input that never ends. Read as a whole archive it has something
    // after it; read to the archive's end it is fine.
    let endless = || Endless {
        start: archive.clone(),
        read: 0,
    };
    let mut input = endless();
    let mut reader = ArchiveReader::new(&mut input).unwrap();
    let error = reader.read_to_end(&mut Vec::new()).unwrap_err();
    assert!(matches!(
        error.get_ref().and_then(|inner| inner.downcast_ref()),
        Some(EngineError::TrailingData)
    ));

    let mut input = endless();
    let mut reader = ArchiveReader::new(&mut input)
        .unwrap()
        .stopping_at_its_end();
    let mut back = Vec::new();
    reader.read_to_end(&mut back).unwrap();
    assert!(back == plain);
    // Asked again, it still says "the end", and still reads nothing more.
    assert_eq!(reader.read(&mut [0u8; 8]).unwrap(), 0);
    assert_eq!(input.read, archive.len());

    // What follows the archive is there for whoever reads next.
    let mut both = archive.clone();
    both.extend_from_slice(b"the next message");
    let mut input = &both[..];
    let mut reader = ArchiveReader::new(&mut input)
        .unwrap()
        .stopping_at_its_end();
    reader.read_to_end(&mut back).unwrap();
    assert_eq!(input, b"the next message");
}

/// An output that takes some bytes and then fails, once.
struct FailsOnce {
    inner: Cursor<Vec<u8>>,
    room: usize,
    failed: bool,
}

impl Write for FailsOnce {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.failed && buf.len() > self.room {
            // Part of it goes out, as on a disk that fills up.
            self.inner.write_all(&buf[..self.room])?;
            self.failed = true;
            return Err(std::io::Error::other("no room"));
        }
        if !self.failed {
            self.room -= buf.len();
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for FailsOnce {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

/// After a write to its output failed, a writer does not go on: part of a
/// block may be out, and anything written after it would lie where the
/// directory does not say. `finish` must not return an archive.
#[test]
fn a_writer_whose_output_failed_stays_failed() {
    let plain = noise(4000);
    // Room for the header, the directory, and part of the first block.
    let output = FailsOnce {
        inner: Cursor::new(Vec::new()),
        room: 26 + 4 * 12 + 300,
        failed: false,
    };
    let mut writer = ArchiveWriter::new(output, plain.len() as u64, &options(1000)).unwrap();
    let error = writer.write_all(&plain).unwrap_err();
    assert_eq!(error.to_string(), "no room");
    // The output works again; the writer does not.
    assert!(writer.write(b"x").is_err());
    assert!(writer.write_all(&plain[1000..]).is_err());
    assert!(matches!(writer.finish(), Err(EngineError::Io(_))));

    // The same when the failing block is the last one, written by `finish`.
    let output = FailsOnce {
        inner: Cursor::new(Vec::new()),
        room: 26 + 12 + 100,
        failed: false,
    };
    let mut writer = ArchiveWriter::new(output, 900, &options(1000)).unwrap();
    writer.write_all(&plain[..900]).unwrap();
    assert!(matches!(writer.finish(), Err(EngineError::Io(_))));
}

/// A file opened to append puts every write at its end, wherever the
/// writer went to first. The directory then lands after the blocks and the
/// room kept for it stays empty: not an archive. The writer must say so,
/// and not hand it back as done.
#[test]
fn a_writer_refuses_an_output_that_only_appends() {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("stream-append.ppmo");
    let _ = std::fs::remove_file(&path);
    std::fs::write(&path, b"").unwrap();
    let plain = text(5000);

    let output = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let done = compress_stream(&plain[..], plain.len() as u64, output, &options(1024));
    assert!(
        matches!(&done, Err(EngineError::Io(error)) if error.kind() == std::io::ErrorKind::InvalidInput),
        "{done:?}"
    );

    // The same file opened to write takes the archive.
    let output = std::fs::File::create(&path).unwrap();
    compress_stream(&plain[..], plain.len() as u64, output, &options(1024)).unwrap();
    assert!(decompress(&std::fs::read(&path).unwrap()).unwrap() == plain);
    let _ = std::fs::remove_file(&path);
}

/// An input that gives what it has a few bytes at a time, and now and then
/// says it was interrupted, as a pipe or a socket does.
struct Halting<'a> {
    data: &'a [u8],
    calls: usize,
}

impl Read for Halting<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.calls += 1;
        if self.calls.is_multiple_of(3) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let now = buf.len().min(self.data.len()).min(1 + self.calls % 5);
        buf[..now].copy_from_slice(&self.data[..now]);
        self.data = &self.data[now..];
        Ok(now)
    }
}

/// Reads that come short and reads that are interrupted change nothing:
/// the header, the directory, the blocks and the data to compress are all
/// asked for again until they are whole.
#[test]
fn short_and_interrupted_reads_change_nothing() {
    let plain = text(3000);
    let archive = compress(&plain, &options(700)).unwrap();
    let halting = |data| Halting { data, calls: 0 };

    // Compressing from such an input makes the same archive.
    let mut made = Cursor::new(Vec::new());
    compress_stream(
        halting(&plain[..]),
        plain.len() as u64,
        &mut made,
        &options(700),
    )
    .unwrap();
    assert!(made.into_inner() == archive);

    // Reading an archive from one gives the same bytes: all at once,
    let mut out = Vec::new();
    decompress_stream(halting(&archive[..]), &mut out, &DecodeLimits::UNLIMITED).unwrap();
    assert!(out == plain);
    // and through a reader, whose own `read` passes an interruption on to
    // the caller, as `Read` allows; asked again, it goes on where it was.
    // The header and the directory are read in `with_limits`.
    let mut reader =
        ArchiveReader::with_limits(halting(&archive[..]), &DecodeLimits::UNLIMITED).unwrap();
    let mut out = Vec::new();
    // `read_to_end` asks again after an interruption.
    reader.read_to_end(&mut out).unwrap();
    assert!(out == plain);

    // Cut short, the same input is an archive cut short, at every length.
    for cut in [0, 10, 25, 26, 40, archive.len() - 1] {
        let mut out = Vec::new();
        assert!(matches!(
            decompress_stream(halting(&archive[..cut]), &mut out, &DecodeLimits::UNLIMITED),
            Err(EngineError::Truncated)
        ));
    }
}

/// `compress` with `parallel: true` (its default) says so in the header's
/// flags; a writer compresses blocks one after another and says that. So
/// the two archives of the same input differ in that one bit and in the
/// header's checksum over it, and in nothing else.
#[test]
fn a_writer_and_compress_with_threads_differ_only_in_the_flag() {
    let plain = text(200_000);
    let with_threads = CompressOptions {
        parallel: true,
        ..options(65536)
    };
    let from_compress = compress(&plain, &with_threads).unwrap();
    let mut from_writer = Cursor::new(Vec::new());
    compress_stream(
        &plain[..],
        plain.len() as u64,
        &mut from_writer,
        &with_threads,
    )
    .unwrap();
    let from_writer = from_writer.into_inner();

    assert_eq!(from_compress[5], 1);
    assert_eq!(from_writer[5], 0);
    assert!(from_compress[..5] == from_writer[..5]);
    assert!(from_compress[6..22] == from_writer[6..22]);
    assert!(from_compress[26..] == from_writer[26..]);
}

/// An archive the limits refuse is refused as that, by both ways in, even
/// when its directory is damaged as well: the limits are asked of the
/// header before the directory is looked at.
#[test]
fn the_limits_are_asked_before_the_directory_on_both_ways_in() {
    let plain = text(100);
    let mut archive = compress(&plain, &options(10)).unwrap();
    // A byte of the first directory entry.
    archive[30] = 9;
    let limits = DecodeLimits::new(1 << 20, u64::MAX).with_max_blocks(5);

    assert!(matches!(
        decompress_with_limits(&archive, &limits),
        Err(EngineError::LimitExceeded)
    ));
    assert!(matches!(
        verify_with_limits(&archive, &limits),
        Err(EngineError::LimitExceeded)
    ));
    let mut out = Vec::new();
    assert!(matches!(
        decompress_stream(&archive[..], &mut out, &limits),
        Err(EngineError::LimitExceeded)
    ));
    // Within the limits, the damage is what is found.
    let wide = DecodeLimits::UNLIMITED;
    assert!(matches!(
        decompress_with_limits(&archive, &wide),
        Err(EngineError::InvalidHeader)
    ));
    assert!(matches!(
        decompress_stream(&archive[..], &mut out, &wide),
        Err(EngineError::InvalidHeader)
    ));
}
