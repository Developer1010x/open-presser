//! Top-level decompress() entry point.

use crate::{
    block::decompress_block,
    format::{crc32, read_header},
    EngineError,
};

/// Decompress a PPMO-compressed buffer and return the original bytes.
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, EngineError> {
    let (header, directory, mut data_offset) = read_header(input)?;

    let mut out = Vec::with_capacity(header.original_size as usize);

    for entry in directory.iter() {
        let end = data_offset + entry.compressed_len as usize;
        if end > input.len() {
            return Err(EngineError::DecompressError("truncated block data".into()));
        }
        let block_data = &input[data_offset..end];

        let raw = decompress_block(block_data, entry.uncompressed_len as usize)?;

        // Verify block CRC32
        let block_crc = crc32(&raw);
        if block_crc != entry.crc32 {
            return Err(EngineError::ChecksumMismatch);
        }

        out.extend_from_slice(&raw);
        data_offset = end;
    }

    if out.len() as u64 != header.original_size {
        return Err(EngineError::DecompressError(format!(
            "size mismatch: expected {} bytes, got {}",
            header.original_size,
            out.len()
        )));
    }

    Ok(out)
}
