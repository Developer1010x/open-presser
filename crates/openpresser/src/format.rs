//! PPMO file format constants and header I/O.
//!
//! Layout:
//!   0    4   Magic b"PPMO"
//!   4    1   Version: 0x02 is written; 0x01 is still read
//!   5    1   Flags  (bit0 = parallel)
//!   6    4   u32 LE block count
//!  10    8   u64 LE original size
//!  18    4   u32 LE block size
//!  22    4   u32 LE CRC32 of header bytes 0..22
//!  26   N×12 Block directory: (compressed_len u32, uncompressed_len u32, crc32 u32)
//!   —    —   Block data (concatenated). In version 2 each block starts
//!            with a byte for its kind: 0 kept as it is, 1 packed.

use crate::EngineError;

/// Magic bytes at offset 0 of every PPMO archive.
pub(crate) const MAGIC: &[u8; 4] = b"PPMO";
/// Format version 1: every block is packed, in the form with a pivot and
/// plain 16-bit distances. Still read; written only by
/// [`compress_v1`](crate::compress_v1).
pub const VERSION_1: u8 = 0x01;
/// Format version 2: every block starts with a byte that says whether it
/// is stored as it is (0) or packed (1), and a packed block is in the form
/// with coded distances.
pub const VERSION_2: u8 = 0x02;
/// The version written by [`compress`](crate::compress) and
/// [`ArchiveWriter`](crate::ArchiveWriter).
pub const VERSION: u8 = VERSION_2;
/// Flag bit set in the header when the blocks were compressed in parallel.
pub(crate) const FLAG_PARALLEL: u8 = 0x01;
/// Length of the fixed-size part of the header, before the block directory.
pub const HEADER_BASE_LEN: usize = 26;
/// Size on disk of one block-directory entry (`compressed_len`,
/// `uncompressed_len`, `crc32`, each `u32` LE).
pub const DIR_ENTRY_LEN: usize = 12;

/// Compute CRC32 (ISO 3309 / IEEE 802.3) of `data`.
pub fn crc32(data: &[u8]) -> u32 {
    const TABLES: [[u32; 256]; 8] = make_crc_tables();
    let mut crc: u32 = 0xFFFF_FFFF;
    // Eight bytes at a step ("slicing by eight"): one look-up in each of
    // eight tables, which do not wait for each other, where the plain way
    // is eight look-ups that each wait for the one before.
    let (eights, rest) = data.as_chunks::<8>();
    for chunk in eights {
        let low = crc ^ u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        crc = TABLES[7][(low & 0xFF) as usize]
            ^ TABLES[6][((low >> 8) & 0xFF) as usize]
            ^ TABLES[5][((low >> 16) & 0xFF) as usize]
            ^ TABLES[4][(low >> 24) as usize]
            ^ TABLES[3][chunk[4] as usize]
            ^ TABLES[2][chunk[5] as usize]
            ^ TABLES[1][chunk[6] as usize]
            ^ TABLES[0][chunk[7] as usize];
    }
    for &b in rest {
        crc = TABLES[0][((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// `TABLES[0]` is the usual table for one byte. `TABLES[k][i]` is the
/// checksum register after the byte `i` and then `k` bytes of zeros.
const fn make_crc_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0usize;
        while k < 8 {
            if c & 1 != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            k += 1;
        }
        tables[0][i] = c;
        i += 1;
    }
    let mut k = 1usize;
    while k < 8 {
        let mut i = 0usize;
        while i < 256 {
            let before = tables[k - 1][i];
            tables[k][i] = tables[0][(before & 0xFF) as usize] ^ (before >> 8);
            i += 1;
        }
        k += 1;
    }
    tables
}

/// The fixed-size part of a PPMO archive header.
#[derive(Debug, Clone)]
pub struct PpmoHeader {
    /// The format version: [`VERSION_1`] or [`VERSION_2`].
    pub version: u8,
    /// Bit flags describing how the archive was produced. See
    /// bit 0 says the blocks were compressed in parallel.
    pub flags: u8,
    /// Number of blocks in the archive.
    pub block_count: u32,
    /// Total size, in bytes, of the original (uncompressed) data.
    pub original_size: u64,
    /// Configured block size in bytes. Every block but the last is exactly
    /// this large.
    pub block_size: u32,
}

/// One entry of the per-archive block directory.
#[derive(Debug, Clone)]
pub struct BlockEntry {
    /// Size of the block's compressed payload.
    pub compressed_len: u32,
    /// Size of the block after decompression.
    pub uncompressed_len: u32,
    /// CRC32 of the block's uncompressed bytes.
    pub crc32: u32,
}

/// Serialise the full file header (base + block directory) to a `Vec<u8>`.
pub fn write_header(hdr: &PpmoHeader, directory: &[BlockEntry]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(HEADER_BASE_LEN + directory.len() * DIR_ENTRY_LEN);

    // bytes 0..22 (before CRC field)
    buf.extend_from_slice(MAGIC); // 0
    buf.push(hdr.version); // 4
    buf.push(hdr.flags); // 5
    buf.extend_from_slice(&hdr.block_count.to_le_bytes()); // 6
    buf.extend_from_slice(&hdr.original_size.to_le_bytes()); // 10
    buf.extend_from_slice(&hdr.block_size.to_le_bytes()); // 18

    // CRC32 over bytes 0..22
    let header_crc = crc32(&buf[..22]);
    buf.extend_from_slice(&header_crc.to_le_bytes()); // 22

    // Block directory
    for entry in directory {
        buf.extend_from_slice(&entry.compressed_len.to_le_bytes());
        buf.extend_from_slice(&entry.uncompressed_len.to_le_bytes());
        buf.extend_from_slice(&entry.crc32.to_le_bytes());
    }

    buf
}

/// Parse and check the file header and the block directory of `data`.
/// Returns `(PpmoHeader, Vec<BlockEntry>, data_offset)`.
///
/// What comes back is consistent with itself and with the length of `data`:
///
/// - the block size is not zero;
/// - every block but the last is exactly one block size long, and the last
///   is between one byte and one block size;
/// - no block is stored in more bytes than a block of its length can take;
/// - the block lengths add up to the original size;
/// - the directory and the blocks fill `data` exactly, with nothing after.
///
/// Nothing is allocated on the word of the input alone: the directory is
/// read only after `data` is known to be long enough to hold it.
pub(crate) fn read_header(
    data: &[u8],
) -> Result<(PpmoHeader, Vec<BlockEntry>, usize), EngineError> {
    let Some(base) = data.first_chunk::<HEADER_BASE_LEN>() else {
        return Err(EngineError::Truncated);
    };
    let header = parse_base(base)?;

    // The directory must be inside the input before any of it is read.
    let dir_len = (header.block_count as usize)
        .checked_mul(DIR_ENTRY_LEN)
        .ok_or(EngineError::Truncated)?;
    let dir_end = HEADER_BASE_LEN
        .checked_add(dir_len)
        .ok_or(EngineError::Truncated)?;
    let Some(dir_bytes) = data.get(HEADER_BASE_LEN..dir_end) else {
        return Err(EngineError::Truncated);
    };

    let mut directory = Vec::with_capacity(header.block_count as usize);
    let mut check = DirectoryCheck::new(&header);
    for entry in dir_bytes.as_chunks::<{ DIR_ENTRY_LEN }>().0 {
        directory.push(check.entry(entry)?);
    }
    let packed_total = check.finish()?;

    let blocks_len = (data.len() - dir_end) as u64;
    if packed_total > blocks_len {
        return Err(EngineError::Truncated);
    }
    if packed_total < blocks_len {
        return Err(EngineError::TrailingData);
    }

    Ok((header, directory, dir_end))
}

/// The first 26 bytes of an archive: magic, version, the four header
/// fields, and their checksum. The block size is not zero in what comes
/// back.
pub(crate) fn parse_base(base: &[u8; HEADER_BASE_LEN]) -> Result<PpmoHeader, EngineError> {
    if &base[0..4] != MAGIC {
        return Err(EngineError::BadMagic);
    }
    let version = base[4];
    if version != VERSION_1 && version != VERSION_2 {
        return Err(EngineError::UnsupportedVersion);
    }

    let flags = base[5];
    let block_count = le_u32(&base[6..10]);
    let original_size = u64::from_le_bytes([
        base[10], base[11], base[12], base[13], base[14], base[15], base[16], base[17],
    ]);
    let block_size = le_u32(&base[18..22]);

    if le_u32(&base[22..26]) != crc32(&base[0..22]) {
        return Err(EngineError::ChecksumMismatch);
    }
    if block_size == 0 {
        return Err(EngineError::InvalidHeader);
    }
    // Version 2 reserves every flag bit above bit 0: a later feature that
    // changes how an archive reads will set one of them, and this reader is
    // right to refuse that archive rather than guess. Version 1 kept this
    // byte open, so its archives are read as before.
    if version == VERSION_2 && flags & !FLAG_PARALLEL != 0 {
        return Err(EngineError::InvalidHeader);
    }
    Ok(PpmoHeader {
        version,
        flags,
        block_count,
        original_size,
        block_size,
    })
}

/// The most bytes the stored form of a block of `plain_len` bytes can have:
/// the two numbers in front, the largest code table, 31 bits for each token
/// (there are at most as many tokens as bytes), and the end code. An entry
/// that claims more cannot be a block, and need not be read to find out.
pub(crate) fn largest_packed_len(plain_len: u32) -> u64 {
    8 + 2 + 516 * 3 + 4 * u64::from(plain_len) + 2
}

/// Whether a block of `plain_len` bytes can take `compressed_len` bytes in
/// an archive of this version.
///
/// Version 2: at least the byte that says what kind of block it is, and at
/// most that byte and the block as it is: so a reader never holds more of
/// the archive than one block and one byte. A packed block that is not
/// shorter than its data has no reason to exist; the directory cannot tell
/// a block's kind, so that one is refused when the block is read
/// (`Decoder::archive_block`).
fn block_len_ok(version: u8, compressed_len: u32, plain_len: u32) -> bool {
    if version == VERSION_1 {
        u64::from(compressed_len) <= largest_packed_len(plain_len)
    } else {
        compressed_len >= 1 && u64::from(compressed_len) <= u64::from(plain_len) + 1
    }
}

/// Checks the entries of a block directory one after another against the
/// header, as they are read: from a slice, or from a stream that has not
/// been read to its end.
pub(crate) struct DirectoryCheck {
    version: u8,
    block_count: u32,
    block_size: u32,
    original_size: u64,
    seen: u32,
    plain_total: u64,
    packed_total: u64,
}

impl DirectoryCheck {
    pub(crate) fn new(header: &PpmoHeader) -> Self {
        Self {
            version: header.version,
            block_count: header.block_count,
            block_size: header.block_size,
            original_size: header.original_size,
            seen: 0,
            plain_total: 0,
            packed_total: 0,
        }
    }

    /// The next entry, checked. Call it for each of the header's
    /// `block_count` entries, in order.
    pub(crate) fn entry(&mut self, raw: &[u8; DIR_ENTRY_LEN]) -> Result<BlockEntry, EngineError> {
        let compressed_len = le_u32(&raw[0..4]);
        let uncompressed_len = le_u32(&raw[4..8]);
        let block_crc = le_u32(&raw[8..12]);

        self.seen += 1;
        let is_last = self.seen == self.block_count;
        let length_ok = if is_last {
            uncompressed_len >= 1 && uncompressed_len <= self.block_size
        } else {
            uncompressed_len == self.block_size
        };
        if !length_ok || !block_len_ok(self.version, compressed_len, uncompressed_len) {
            return Err(EngineError::InvalidHeader);
        }
        // Two sums of at most 2^32 values below 2^32 each: no overflow.
        self.plain_total += u64::from(uncompressed_len);
        self.packed_total += u64::from(compressed_len);

        Ok(BlockEntry {
            compressed_len,
            uncompressed_len,
            crc32: block_crc,
        })
    }

    /// After the last entry: whether the block lengths add up to the size
    /// in the header. Returns how many bytes the blocks take together.
    pub(crate) fn finish(&self) -> Result<u64, EngineError> {
        if self.plain_total != self.original_size {
            return Err(EngineError::InvalidHeader);
        }
        Ok(self.packed_total)
    }
}

/// Four bytes as a little-endian number. The callers pass slices of exactly
/// four bytes.
fn le_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        let hdr = PpmoHeader {
            version: VERSION_1,
            flags: FLAG_PARALLEL,
            block_count: 3,
            original_size: 2 * 65536 + 1024,
            block_size: 65536,
        };
        let dir = vec![
            BlockEntry {
                compressed_len: 1234,
                uncompressed_len: 65536,
                crc32: 0xDEAD_BEEF,
            },
            BlockEntry {
                compressed_len: 999,
                uncompressed_len: 65536,
                crc32: 0xCAFE_BABE,
            },
            BlockEntry {
                compressed_len: 50,
                uncompressed_len: 1024,
                crc32: 0x1234_5678,
            },
        ];

        let mut bytes = write_header(&hdr, &dir);
        // The blocks themselves: the header is only valid in front of them.
        bytes.resize(bytes.len() + 1234 + 999 + 50, 0);
        let (hdr2, dir2, offset) = read_header(&bytes).unwrap();

        assert_eq!(hdr2.flags, hdr.flags);
        assert_eq!(hdr2.block_count, hdr.block_count);
        assert_eq!(hdr2.original_size, hdr.original_size);
        assert_eq!(hdr2.block_size, hdr.block_size);
        assert_eq!(dir2.len(), dir.len());
        for (a, b) in dir.iter().zip(dir2.iter()) {
            assert_eq!(a.compressed_len, b.compressed_len);
            assert_eq!(a.uncompressed_len, b.uncompressed_len);
            assert_eq!(a.crc32, b.crc32);
        }
        assert_eq!(offset, HEADER_BASE_LEN + 3 * 12);
    }

    /// The fast checksum against the plainest one, a bit at a time, for
    /// every length from 0 to 300 (so every count of bytes left over after
    /// the steps of eight) and at every start within a step.
    #[test]
    fn crc32_is_the_bit_by_bit_checksum() {
        fn plain(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &byte in data {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        0xEDB8_8320 ^ (crc >> 1)
                    } else {
                        crc >> 1
                    };
                }
            }
            crc ^ 0xFFFF_FFFF
        }
        let data: Vec<u8> = (0..310u32).map(|i| (i * 31 + i / 7 + 5) as u8).collect();
        for start in 0..9 {
            for len in 0..=300 {
                let piece = &data[start..start + len];
                assert_eq!(crc32(piece), plain(piece), "start {start}, length {len}");
            }
        }
    }

    #[test]
    fn crc32_known_vector() {
        // CRC32 of b"123456789" == 0xCBF43926
        assert_eq!(crc32(b"123456789"), 0xCBF43926);
    }

    #[test]
    fn header_bad_magic() {
        let mut bytes = write_header(
            &PpmoHeader {
                version: VERSION_1,
                flags: 0,
                block_count: 0,
                original_size: 0,
                block_size: 65536,
            },
            &[],
        );
        bytes[0] = b'X';
        assert!(matches!(read_header(&bytes), Err(EngineError::BadMagic)));
    }

    #[test]
    fn header_bad_crc() {
        let mut bytes = write_header(
            &PpmoHeader {
                version: VERSION_1,
                flags: 0,
                block_count: 0,
                original_size: 0,
                block_size: 65536,
            },
            &[],
        );
        bytes[22] ^= 0xFF; // corrupt CRC
        assert!(matches!(
            read_header(&bytes),
            Err(EngineError::ChecksumMismatch)
        ));
    }
}
