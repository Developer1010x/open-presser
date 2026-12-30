# Requirements

These requirements were written from the existing code. They describe what it
does, not an earlier specification.

## Purpose

Lossless compression of files and byte buffers with a custom codec (PPMO), and
comparison of that codec with gzip and zstd.

## Users

- Command-line users who compress, restore and check files.
- Rust developers who call the `openpresser` library.
- Anyone studying or measuring the codec.

## Functional requirements

| ID | The software shall | Where in the code |
|----|--------------------|-------------------|
| F1 | Compress a buffer or file into a PPMO archive | `openpresser/src/compress.rs`, `block.rs`; `cli/src/main.rs` (`compress`) |
| F2 | Restore the original bytes from an archive | `openpresser/src/decompress.rs`; CLI `decompress` |
| F3 | Let the user set block size, search depth and parallelism | `CompressOptions` in `compress.rs`; `--block-kb`, `--depth`. The command line tool compresses on one thread; `--no-parallel` is accepted and changes nothing |
| F4 | Report archive metadata without decoding blocks | `inspect` in `openpresser/src/info.rs`; CLI `info` |
| F5 | Verify every block of an archive | `verify` in `info.rs`; CLI `verify` |
| F6 | Reject a bad magic number, version or header checksum | `read_header` in `openpresser/src/format.rs` |
| F8 | Read archives of format version 1 as well as version 2, and write version 1 on request | `Decoder::archive_block` in `openpresser/src/codec.rs`; `compress_v1`. The kept archives in `testdata/golden/` are read in `tests/golden.rs` and `tests/stream.rs` |
| F7 | Benchmark PPMO, gzip and zstd and print a Weissman score | `weissman/src/lib.rs`; CLI `bench`, `score` |

Paths are relative to `crates/`.

## Non-functional requirements

| ID | Requirement | How it is checked |
|----|-------------|-------------------|
| N1 | Lossless round trip | Round-trip tests in `openpresser/tests/roundtrip.rs` and in `lz.rs`, `middle_out.rs` and `huffman.rs` (`cargo test`) |
| N2 | Accidental corruption and truncation are detected | `verify_detects_corruption` and `verify_detects_truncation` in `info.rs`; every changed byte of a small archive gives an error or the right bytes, for version 1 in `tests/hostile.rs` and for version 2 in `tests/v2.rs`; every cut of a version 2 archive gives an error (`tests/v2.rs`), and every cut of a version 1 archive is tried and must not make the decoder fall over (`tests/hostile.rs`) |
| N3 | Blocks can be compressed in parallel with the same restored output | `parallel_equals_sequential` in `tests/roundtrip.rs` |
| N4 | Compression speed and ratio can be measured, and are compared with gzip and zstd | `openpresser measure --compare`; `docs/BENCH.md` holds the files, the tables and the targets, which are proposed and not yet agreed |
| N5 | Safe handling of untrusted archives | Hand-made hostile inputs in `tests/hostile.rs` (version 1) and `tests/v2.rs` (version 2), `DecodeLimits` in `tests/limits.rs`, memory measured in `tests/alloc.rs`, property tests in `tests/properties.rs`, and five fuzz targets run for an hour each with no finding, on the code of format version 2 on 30 December 2026 (`docs/FUZZING.md`). 64-bit Linux only |
| N6 | A long input is coded in memory that does not grow with its length | `Encoder`, `Decoder`, `ArchiveWriter`, `ArchiveReader`. `tests/steady.rs` (no request for memory after the first block) and `tests/memory.rs` (the most held, for 1 MiB, 6 MiB and, run by hand, 1 GiB: `docs/DESIGN.md`, Memory) |

## Environment

- Rust 1.88+ (2021 edition) and Cargo. The minimum is declared in
  `Cargo.toml` and checked in CI.
- A C compiler, needed only by the `weissman` and CLI crates because the
  `zstd` dependency builds the C zstd library; the core `openpresser` crate
  has no C dependency.
- Dependency versions are locked in `Cargo.lock`.

## Out of scope

The code does not provide:

- encryption or authentication;
- archives of several files or directories, or file metadata;
- an archive written without knowing the length of the input first, or to an output that cannot seek: the format puts the block directory in front of the blocks;
- parallel decompression;
- compatibility with gzip, zstd or other formats.
