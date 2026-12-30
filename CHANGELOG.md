# Changelog

This project follows [Semantic Versioning](https://semver.org/). Before 1.0, a
new minor version may break the API.

## 0.1.0 (not yet released)

First release of the `openpresser` library.

- PPMO archives: independent blocks, LZ77 matching with lazy matching, Huffman
  coding, a CRC32 per block. The layout is in [docs/FORMAT.md](docs/FORMAT.md).
- Writes format version 2. Reads versions 1 and 2. `compress_v1` still writes
  version 1.
- Whole inputs (`compress`, `decompress`), streams (`ArchiveWriter`,
  `ArchiveReader`, `compress_stream`, `decompress_stream`) and single blocks
  (`Encoder`, `Decoder`).
- `inspect` and `verify`.
- `DecodeLimits` for input from somebody else.
- The `parallel` feature, on by default, compresses blocks with `rayon`.
- Minimum Rust version 1.88.
- Test vectors and a reference decoder for other implementations.
