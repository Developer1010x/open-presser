//! Archives written to and read from streams, one block in memory at a
//! time.
//!
//! [`compress`](crate::compress) and [`decompress`](crate::decompress) hold
//! the whole input and the whole output. [`ArchiveWriter`] and
//! [`ArchiveReader`] hold one block, its coded form, and the block
//! directory (12 bytes for a block), however long the archive is.
//!
//! The coded bytes an [`ArchiveWriter`] and [`compress`] put out are the
//! same, except that [`compress`] marks the parallel flag in the header
//! when it was built with that feature (and the header CRC changes with
//! it): the writer does not, because it codes blocks one at a time. Both
//! archives decode to the same plain bytes.
//!
//! ```
//! use std::io::{Cursor, Read, Write};
//! use openpresser::{ArchiveReader, ArchiveWriter, CompressOptions};
//!
//! let plain = b"one block in memory at a time. ".repeat(100);
//!
//! // The length is given first: the header of an archive holds it.
//! let mut writer =
//!     ArchiveWriter::new(Cursor::new(Vec::new()), plain.len() as u64, &CompressOptions::default())
//!         .unwrap();
//! writer.write_all(&plain).unwrap();
//! let archive = writer.finish().unwrap().into_inner();
//!
//! let mut back = Vec::new();
//! ArchiveReader::new(&archive[..]).unwrap().read_to_end(&mut back).unwrap();
//! assert_eq!(back, plain);
//! ```
//!
//! Two things follow from the format, which puts the block directory in
//! front of the blocks:
//!
//! - The writer must be told the length of the input before the first
//!   byte, and its output must be able to seek: the directory is filled in
//!   at the end. A length that is not known, or an output that cannot
//!   seek, needs [`Encoder`] and a framing of the caller's own.
//! - A block that would not get shorter is written as it is, behind a byte
//!   that says so (format version 2). A reader takes archives of version 1
//!   too, in which every block is packed.

use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::codec::{Decoder, Encoder};
use crate::compress::CompressOptions;
use crate::decompress::DecodeLimits;
use crate::format::{
    crc32, parse_base, write_header, BlockEntry, DirectoryCheck, PpmoHeader, DIR_ENTRY_LEN,
    HEADER_BASE_LEN, VERSION,
};
use crate::info::ArchiveInfo;
use crate::EngineError;

/// An [`EngineError`] as the error of a `Read` or `Write` call.
fn as_io(error: EngineError) -> io::Error {
    match error {
        EngineError::Io(error) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other),
    }
}

/// The other way: the [`EngineError`] an `io::Error` was made from, or the
/// `io::Error` itself as [`EngineError::Io`].
fn from_io(error: io::Error) -> EngineError {
    if error
        .get_ref()
        .is_some_and(|inner| inner.is::<EngineError>())
    {
        if let Some(Ok(inner)) = error.into_inner().map(|inner| inner.downcast()) {
            return *inner;
        }
        // Not reached: the check above saw an `EngineError` inside.
        return EngineError::InvalidHeader;
    }
    EngineError::Io(error)
}

/// How many bytes of an archive come before its blocks.
fn blocks_start(block_count: u32) -> u64 {
    HEADER_BASE_LEN as u64 + u64::from(block_count) * DIR_ENTRY_LEN as u64
}

// ─────────────────────────────────────────────────────────────── writing

/// Writes an archive to `W` from bytes given to it through [`Write`].
///
/// Call [`finish`](Self::finish) after the last byte. An archive whose
/// writer was dropped without it has an empty directory and cannot be
/// read.
pub struct ArchiveWriter<W: Write + Seek> {
    inner: W,
    /// Where in `inner` the archive begins.
    start: u64,
    block_size: usize,
    original_size: u64,
    /// Bytes taken so far.
    taken: u64,
    /// The block being filled.
    block: Vec<u8>,
    packed: Vec<u8>,
    encoder: Encoder,
    directory: Vec<BlockEntry>,
    /// A write to `inner` failed. How much of a block went out is not
    /// known, so nothing more can be written that a reader could find.
    failed: bool,
}

/// What a writer answers once a write to its output has failed.
fn writer_failed() -> io::Error {
    io::Error::other("an earlier write of this archive failed")
}

impl<W: Write + Seek> ArchiveWriter<W> {
    /// Starts an archive of exactly `original_size` bytes at the place
    /// `inner` stands at. The header and room for the directory are written
    /// at once.
    ///
    /// `options.parallel` is not used: blocks are compressed one after
    /// another, and the header says so. [`EngineError::InvalidOptions`] for
    /// a block size the format cannot hold, as [`compress`](crate::compress)
    /// gives.
    pub fn new(
        mut inner: W,
        original_size: u64,
        options: &CompressOptions,
    ) -> Result<Self, EngineError> {
        if options.block_size == 0 || options.block_size as u64 > u64::from(u32::MAX) {
            return Err(EngineError::InvalidOptions);
        }
        let blocks = original_size.div_ceil(options.block_size as u64);
        let Ok(block_count) = u32::try_from(blocks) else {
            return Err(EngineError::InvalidOptions);
        };
        let mut directory = Vec::new();
        directory
            .try_reserve_exact(block_count as usize)
            .map_err(|_| EngineError::LimitExceeded)?;

        let start = inner.stream_position()?;
        let header = PpmoHeader {
            version: VERSION,
            flags: 0,
            block_count,
            original_size,
            block_size: options.block_size as u32,
        };
        inner.write_all(&write_header(&header, &[]))?;
        // Room for the directory, filled in by `finish`.
        let zeros = [0u8; 4096];
        let mut left = u64::from(block_count) * DIR_ENTRY_LEN as u64;
        while left > 0 {
            let now = left.min(zeros.len() as u64) as usize;
            inner.write_all(&zeros[..now])?;
            left -= now as u64;
        }

        Ok(Self {
            inner,
            start,
            block_size: options.block_size,
            original_size,
            taken: 0,
            block: Vec::new(),
            packed: Vec::new(),
            encoder: Encoder::new(options.max_depth),
            directory,
            failed: false,
        })
    }

    /// Compresses the block that was filled and writes it out. After an
    /// error the writer has failed for good.
    fn write_block(&mut self) -> io::Result<()> {
        self.encoder
            .archive_block(VERSION, &self.block, &mut self.packed);
        let Ok(compressed_len) = u32::try_from(self.packed.len()) else {
            // A block close to 4 GiB of data that does not compress.
            self.failed = true;
            return Err(as_io(EngineError::InvalidOptions));
        };
        if let Err(error) = self.inner.write_all(&self.packed) {
            // Part of the block may be in the output. Writing it again, or
            // the next one after it, would put blocks where the directory
            // does not say they are.
            self.failed = true;
            return Err(error);
        }
        self.directory.push(BlockEntry {
            compressed_len,
            uncompressed_len: self.block.len() as u32,
            crc32: crc32(&self.block),
        });
        self.block.clear();
        Ok(())
    }

    /// Writes the last block and the directory, and gives the output back,
    /// standing at the end of the archive.
    ///
    /// [`EngineError::LengthMismatch`] if fewer bytes were written than the
    /// length given at the start. An error too if an earlier write to the
    /// output failed: what is in the output then is not an archive.
    pub fn finish(mut self) -> Result<W, EngineError> {
        if self.failed {
            return Err(EngineError::Io(writer_failed()));
        }
        if self.taken != self.original_size {
            return Err(EngineError::LengthMismatch);
        }
        if !self.block.is_empty() {
            self.write_block().map_err(from_io)?;
        }
        let end = self.inner.stream_position()?;
        self.inner
            .seek(SeekFrom::Start(self.start + HEADER_BASE_LEN as u64))?;
        // A few thousand entries at a time, not one small write for each.
        let mut bytes = Vec::with_capacity(4096 * DIR_ENTRY_LEN);
        for entries in self.directory.chunks(4096) {
            bytes.clear();
            for entry in entries {
                bytes.extend_from_slice(&entry.compressed_len.to_le_bytes());
                bytes.extend_from_slice(&entry.uncompressed_len.to_le_bytes());
                bytes.extend_from_slice(&entry.crc32.to_le_bytes());
            }
            self.inner.write_all(&bytes)?;
        }
        // The directory must have landed in the room kept for it. On an
        // output that puts every write at its end whatever was sought (a
        // file opened to append), it has not: the output is not an archive.
        if self.inner.stream_position()? != self.start + blocks_start(self.directory.len() as u32) {
            return Err(EngineError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the output does not write where it was told to: \
                 an archive cannot be written to a file opened to append",
            )));
        }
        self.inner.seek(SeekFrom::Start(end))?;
        self.inner.flush()?;
        Ok(self.inner)
    }

    /// How long the finished archive is, known once every block is
    /// written: call it just before [`finish`](Self::finish) for the
    /// length without the last block, or use [`compress_stream`].
    fn archive_len(&self) -> u64 {
        blocks_start(self.directory.len() as u32)
            + self
                .directory
                .iter()
                .map(|entry| u64::from(entry.compressed_len))
                .sum::<u64>()
    }
}

impl<W: Write + Seek> Write for ArchiveWriter<W> {
    /// Takes bytes of the input. More bytes than the length given at the
    /// start is an error of kind `InvalidInput`.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(writer_failed());
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let left = self.original_size - self.taken;
        if left == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "more bytes than the length the archive was started with",
            ));
        }
        let room = self.block_size - self.block.len();
        let now = buf
            .len()
            .min(room)
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        self.block
            .try_reserve(now)
            .map_err(|_| as_io(EngineError::LimitExceeded))?;
        self.block.extend_from_slice(&buf[..now]);
        self.taken += now as u64;
        if self.block.len() == self.block_size {
            self.write_block()?;
        }
        Ok(now)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Reads all of `input`, which must be exactly `original_size` bytes long,
/// and writes it to `output` as an archive. Returns the length of the
/// archive.
///
/// [`EngineError::LengthMismatch`] if `input` is shorter or longer.
pub fn compress_stream<R: Read, W: Write + Seek>(
    mut input: R,
    original_size: u64,
    output: W,
    options: &CompressOptions,
) -> Result<u64, EngineError> {
    let mut writer = ArchiveWriter::new(output, original_size, options)?;
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let got = match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(got) => got,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(EngineError::Io(error)),
        };
        if got as u64 > writer.original_size - writer.taken {
            return Err(EngineError::LengthMismatch);
        }
        writer.write_all(&buffer[..got]).map_err(from_io)?;
    }
    if writer.taken != writer.original_size {
        return Err(EngineError::LengthMismatch);
    }
    if !writer.block.is_empty() {
        writer.write_block().map_err(from_io)?;
    }
    let archive_len = writer.archive_len();
    writer.finish()?;
    Ok(archive_len)
}

// ─────────────────────────────────────────────────────────────── reading

/// Reads an archive from `R` and gives its plain bytes through [`Read`].
///
/// The header and the directory are read and checked when the reader is
/// made, against the caller's [`DecodeLimits`]. Each block is then read,
/// decoded and compared with its checksum before a byte of it is given
/// out. Any input is answered with bytes or an error, as
/// [`decompress`](crate::decompress) answers.
///
/// An error of a `read` call that the archive itself caused has the
/// [`EngineError`] inside it (`error.get_ref()`), and kind `InvalidData`.
/// After an error every further `read` gives an error.
pub struct ArchiveReader<R: Read> {
    inner: R,
    header: PpmoHeader,
    directory: Vec<BlockEntry>,
    /// The entry of the next block to read.
    next: usize,
    decoder: Decoder,
    packed: Vec<u8>,
    /// The block being given out, and how much of it has been.
    plain: Vec<u8>,
    given: usize,
    /// Whether the end of the archive was reached and nothing came after.
    ended: bool,
    failed: bool,
    /// Whether the input is to be left alone after the last block.
    stop_at_end: bool,
}

/// Fills `buf` from `input`. The input ending first is
/// [`EngineError::Truncated`].
fn fill<R: Read>(input: &mut R, buf: &mut [u8]) -> Result<(), EngineError> {
    input.read_exact(buf).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            EngineError::Truncated
        } else {
            EngineError::Io(error)
        }
    })
}

impl<R: Read> ArchiveReader<R> {
    /// Opens an archive within the default [`DecodeLimits`].
    pub fn new(inner: R) -> Result<Self, EngineError> {
        Self::with_limits(inner, &DecodeLimits::default())
    }

    /// Opens an archive within limits of the caller's choosing. The header
    /// and the whole directory are read here.
    pub fn with_limits(mut inner: R, limits: &DecodeLimits) -> Result<Self, EngineError> {
        let mut base = [0u8; HEADER_BASE_LEN];
        fill(&mut inner, &mut base)?;
        let header = parse_base(&base)?;
        // Before the directory: how long it may be is one of the limits.
        limits.check(&header)?;

        let mut directory = Vec::new();
        let mut check = DirectoryCheck::new(&header);
        // Read some hundred entries at a time. Memory for them is taken as
        // they really arrive, never for the number the header gives.
        let mut bytes = [0u8; 256 * DIR_ENTRY_LEN];
        let mut left = header.block_count as usize;
        while left > 0 {
            let now = left.min(256);
            let chunk = &mut bytes[..now * DIR_ENTRY_LEN];
            fill(&mut inner, chunk)?;
            directory
                .try_reserve(now)
                .map_err(|_| EngineError::LimitExceeded)?;
            for entry in chunk.as_chunks::<{ DIR_ENTRY_LEN }>().0 {
                directory.push(check.entry(entry)?);
            }
            left -= now;
        }
        check.finish()?;

        Ok(Self {
            inner,
            header,
            directory,
            next: 0,
            decoder: Decoder::new(),
            packed: Vec::new(),
            plain: Vec::new(),
            given: 0,
            ended: false,
            failed: false,
            stop_at_end: false,
        })
    }

    /// For an input that goes on after the archive, or stays open: a
    /// connection that carries more than this archive, or one the sender
    /// does not close.
    ///
    /// By default a reader takes its input to be the archive and nothing
    /// else, as [`decompress`](crate::decompress) takes a slice: after the
    /// last block it reads once more, and anything but the end of the input
    /// is [`EngineError::TrailingData`]. On an input that stays open that
    /// read waits for ever, and on one that carries more it eats a byte of
    /// what comes next.
    ///
    /// A reader made with this reads exactly the bytes the directory gives
    /// the archive and not one more. [`into_inner`](Self::into_inner) then
    /// gives the input back standing right behind the archive. Give the
    /// reader the input itself for that, not a `BufReader` around it, which
    /// reads ahead.
    pub fn stopping_at_its_end(mut self) -> Self {
        self.stop_at_end = true;
        self
    }

    /// What the header and the directory say about the archive. Known
    /// before any block is read; that the blocks are as the directory says
    /// is only known once they have all been read.
    pub fn info(&self) -> ArchiveInfo {
        let blocks: u64 = self
            .directory
            .iter()
            .map(|entry| u64::from(entry.compressed_len))
            .sum();
        ArchiveInfo::of(&self.header, blocks_start(self.header.block_count) + blocks)
    }

    /// The input, as far as it has been read.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Reads, decodes and checks the next block into `self.plain`.
    fn next_block(&mut self) -> Result<(), EngineError> {
        let entry = &self.directory[self.next];
        let wanted = u64::from(entry.compressed_len);
        // Grown as bytes really arrive. `DirectoryCheck` has refused a
        // length no block of this size can have, so this is bounded by the
        // block size the limits allow.
        self.packed.clear();
        let got = (&mut self.inner)
            .take(wanted)
            .read_to_end(&mut self.packed)?;
        if (got as u64) < wanted {
            return Err(EngineError::Truncated);
        }
        self.decoder.archive_block(
            self.header.version,
            &self.packed,
            entry.uncompressed_len as usize,
            &mut self.plain,
        )?;
        if crc32(&self.plain) != entry.crc32 {
            self.plain.clear();
            return Err(EngineError::ChecksumMismatch);
        }
        self.given = 0;
        self.next += 1;
        Ok(())
    }

    /// After the last block: nothing may follow.
    fn check_end(&mut self) -> Result<(), EngineError> {
        let mut one = [0u8; 1];
        loop {
            match self.inner.read(&mut one) {
                Ok(0) => return Ok(()),
                Ok(_) => return Err(EngineError::TrailingData),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(EngineError::Io(error)),
            }
        }
    }

    fn read_plain(&mut self, buf: &mut [u8]) -> Result<usize, EngineError> {
        loop {
            if self.given < self.plain.len() {
                let now = buf.len().min(self.plain.len() - self.given);
                buf[..now].copy_from_slice(&self.plain[self.given..self.given + now]);
                self.given += now;
                return Ok(now);
            }
            if self.next == self.directory.len() {
                if !self.ended {
                    if !self.stop_at_end {
                        self.check_end()?;
                    }
                    self.ended = true;
                }
                return Ok(0);
            }
            self.next_block()?;
        }
    }
}

impl<R: Read> Read for ArchiveReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "an earlier read of this archive failed",
            ));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        self.read_plain(buf).map_err(|error| {
            self.failed = true;
            as_io(error)
        })
    }
}

/// Reads an archive from `input` and writes its plain bytes to `output`,
/// one block at a time. Returns what the archive's header says.
///
/// `input` must end where the archive ends: this reads on until it does,
/// and anything after the archive is [`EngineError::TrailingData`]. For an
/// input that stays open or carries more, use an [`ArchiveReader`] made
/// with [`stopping_at_its_end`](ArchiveReader::stopping_at_its_end).
///
/// Bytes of the blocks that came before a bad one have been written to
/// `output` by the time the error is returned: a caller that must not keep
/// part of a file writes to a temporary one, as it would for a download.
pub fn decompress_stream<R: Read, W: Write>(
    input: R,
    mut output: W,
    limits: &DecodeLimits,
) -> Result<ArchiveInfo, EngineError> {
    let mut reader = ArchiveReader::with_limits(input, limits)?;
    let info = reader.info();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(got) => output.write_all(&buffer[..got])?,
            Err(error) => return Err(from_io(error)),
        }
    }
    output.flush()?;
    Ok(info)
}
