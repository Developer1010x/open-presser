//! MSB-first bit packing and unpacking used by the Huffman codec.

use crate::EngineError;

/// Packs bits MSB-first into a byte buffer.
///
/// Caller writes a code plus its length; [`finish`](BitWriter::finish) flushes
/// any trailing bits by zero-padding to the next byte boundary.
pub struct BitWriter {
    buf: Vec<u8>,
    acc: u64,
    bits: u32, // bits in accumulator
}

impl Default for BitWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl BitWriter {
    /// Create an empty bit writer.
    pub fn new() -> Self {
        BitWriter {
            buf: Vec::new(),
            acc: 0,
            bits: 0,
        }
    }

    /// A writer that adds its bytes to the end of `buf`, in the memory `buf`
    /// already has. [`finish`](Self::finish) hands the buffer back.
    pub(crate) fn appending_to(buf: Vec<u8>) -> Self {
        BitWriter {
            buf,
            acc: 0,
            bits: 0,
        }
    }

    /// Write `len` bits from `code` (MSB-first, code stored in low bits).
    pub fn write_bits(&mut self, code: u32, len: u8) {
        if len == 0 {
            return;
        }
        self.acc = (self.acc << len) | (code as u64 & ((1u64 << len) - 1));
        self.bits += len as u32;
        while self.bits >= 8 {
            self.bits -= 8;
            self.buf.push((self.acc >> self.bits) as u8);
        }
    }

    /// Flush remaining bits (zero-padded to byte boundary).
    pub fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.buf.push((self.acc << (8 - self.bits)) as u8);
        }
        self.buf
    }
}

/// Reads bits MSB-first from a byte slice, with a 64-bit accumulator kept
/// topped up from the underlying bytes on demand.
pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize, // byte position
    acc: u64,   // bit accumulator (MSB = next bit to read)
    bits: u32,  // bits available in acc
}

impl<'a> BitReader<'a> {
    /// Create a reader over `data`, starting at the first bit of the first byte.
    pub fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    /// Brings the accumulator up to at least 57 bits, or to all the bits
    /// that are left. After it, [`peek32_filled`](Self::peek32_filled) and
    /// [`take`](Self::take) can be used for up to 57 bits together without
    /// looking at the input again.
    #[inline]
    pub(crate) fn fill(&mut self) {
        self.refill();
    }

    /// [`peek32`](Self::peek32) without filling first.
    #[inline]
    pub(crate) fn peek32_filled(&self) -> u32 {
        if self.bits >= 32 {
            (self.acc >> (self.bits - 32)) as u32
        } else {
            (self.acc << (32 - self.bits)) as u32
        }
    }

    /// Takes `n` bits (at most 16) out of the accumulator, without filling
    /// first. [`EngineError::Truncated`] if it does not hold that many:
    /// after [`fill`](Self::fill) that means the input has ended.
    #[inline]
    pub(crate) fn take(&mut self, n: u8) -> Result<u32, EngineError> {
        // Nothing asked for: nothing taken. (With a full accumulator the
        // shifts below would be by 64 bits, which is not allowed.)
        if n == 0 {
            return Ok(0);
        }
        let n = u32::from(n);
        if n > self.bits {
            return Err(EngineError::Truncated);
        }
        self.bits -= n;
        let value = (self.acc >> self.bits) as u32 & ((1u32 << n) - 1);
        self.acc &= (1u64 << self.bits) - 1;
        Ok(value)
    }

    #[inline]
    fn refill(&mut self) {
        while self.bits <= 56 && self.pos < self.data.len() {
            self.acc = (self.acc << 8) | self.data[self.pos] as u64;
            self.pos += 1;
            self.bits += 8;
        }
    }

    /// Return the next up-to-32 bits as a MSB-aligned `u32`, zero-padded on
    /// the right when fewer than 32 bits remain. The bits are not consumed.
    pub fn peek32(&mut self) -> u32 {
        self.refill();
        if self.bits >= 32 {
            (self.acc >> (self.bits - 32)) as u32
        } else {
            (self.acc << (32 - self.bits)) as u32
        }
    }

    /// Consume `n` bits already read with [`peek32`](Self::peek32).
    ///
    /// # Panics
    ///
    /// Panics if `n > 31` because the bit mask is built with a shift.
    pub fn consume(&mut self, n: u8) {
        self.bits = self.bits.saturating_sub(n as u32);
        // Mask off consumed bits
        if self.bits < 64 {
            self.acc &= (1u64 << self.bits) - 1;
        }
    }

    /// How many bits are left to read, in the accumulator and behind it.
    /// In 64 bits: on a 32-bit machine a slice can hold more bits than a
    /// `usize` can count.
    pub(crate) fn bits_left(&self) -> u64 {
        u64::from(self.bits) + (self.data.len() - self.pos) as u64 * 8
    }

    /// Read exactly `n` bits as a u32.
    pub fn read_bits(&mut self, n: u8) -> Result<u32, EngineError> {
        // Nothing asked for: nothing read. (With a full accumulator the
        // shifts below would be by 64 bits, which is not allowed.)
        if n == 0 {
            return Ok(0);
        }
        self.refill();
        if self.bits < n as u32 {
            return Err(EngineError::Truncated);
        }
        self.bits -= n as u32;
        let val = (self.acc >> self.bits) as u32;
        self.acc &= (1u64 << self.bits) - 1;
        Ok(val & ((1u32 << n) - 1))
    }
}
