# Design

## Flow

```mermaid
flowchart LR
    A[Input] --> B[Split into blocks]
    B --> C[Choose pivot]
    C --> D[LZ77: left part]
    C --> E[LZ77: right part]
    D --> F[Join tokens and Huffman-code]
    E --> F
    F --> G[Header + directory + payloads]
```

Decompression reads the header and directory, then for each block in turn
decodes the tokens, rebuilds both parts, joins them and checks the CRC32.

## Modules

| Module | Responsibility |
|--------|----------------|
| `openpresser::compress` | Options and the top-level `compress` |
| `openpresser::decompress` | Top-level `decompress` and size and CRC checks |
| `openpresser::block` | Block splitting, parallel compression, and the one-call forms of coding a block |
| `openpresser::codec` | `Encoder` and `Decoder`: one block at a time, in working memory taken once |
| `openpresser::stream` | `ArchiveWriter` and `ArchiveReader`: archives through `Write` and `Read`, one block in memory |
| `openpresser::middle_out` (crate-private) | Pivot selection and the two-part encoding |
| `openpresser::lz` | Hash chain, tokenising and detokenising |
| `openpresser::huffman` | Length-limited canonical Huffman codes and bit I/O |
| `openpresser::format` | Header, block directory and CRC32 |
| `openpresser::info` | `inspect` and `verify` |
| `weissman` | Benchmarks and score |
| `cli` | The `openpresser` commands |

## Memory

`compress` and `decompress` hold the input and the output whole. `Encoder`,
`Decoder` and the two stream types hold one block and what it takes to code
it, and that does not grow with the length of the input.

What is held for a block of the default 64 KiB:

| Held by | What | Bytes, about |
|---|---|---|
| `Encoder` | the match finder's three tables (head, next, the buckets in use) | 768 K |
| `Encoder` | the tokens of a block, at most one for each byte | 384 K |
| `Encoder` | counts, code lengths and the code table | 30 K |
| `Decoder` | the decode table, 32,768 entries | 128 K |
| `Decoder` | the tokens of a block | 384 K |
| the caller, or a stream type | the block, and its coded form with room for the worst case | 64 K + 264 K |
| a stream type | the directory, 12 bytes for a block | 192 K for 1 GiB |

Two tests measure it rather than add it up.

- `tests/steady.rs` counts every request for memory. After one first block of
  64 KiB that does not compress, 30 more blocks of different kinds go through
  `Encoder` and `Decoder`, in both kinds of block, with no request at all.
- `tests/memory.rs` follows how many bytes are held at once while a stream is
  written to a file as an archive and read back. For 1 MiB and for 6 MiB the
  most held must be under 4 MiB, and the two must not differ by more than
  64 KiB.

The same run for 1 GiB, made on 29 December 2026 (x86-64 Linux, optimised
build, `cargo test --release -p openpresser --test memory -- --ignored
--nocapture`):

| | |
|---|---|
| Stream | 1,073,741,824 bytes, made as it is read: text with stretches that do not compress |
| Archive | 114,050,484 bytes |
| Most held while writing | 1,879,820 bytes |
| Most held while reading | 932,404 bytes |
| Time, writing and reading together | 46 s |

What does grow, slowly: the directory. A reader holds 12 bytes for every
block of the archive it is reading, and `DecodeLimits::max_blocks` bounds
that for an archive from somebody else.

## Container format

Integers are little-endian. The file header and block directory are set out in
the [README](../README.md#file-format). Block payloads follow in directory
order, each laid out as:

| Field | Size |
|-------|------|
| Pivot | u32 |
| Left token count | u32 |
| Huffman table entry count, K | u16 |
| K entries: symbol (u16), code length (u8) | 3K bytes |
| Bitstream, most significant bit first, zero-padded | rest of block |

Symbols 0–255 are literals, 260–514 are match lengths (symbol minus 256) and 515
ends the block. Each match symbol is followed by a 16-bit distance.

## Decisions and trade-offs

| Decision | Benefit | Cost |
|----------|---------|------|
| Independent blocks | Parallel compression; one block decoded at a time | No matches across blocks; a table is stored in every block |
| Two parts split at a pivot | The "middle-out" structure of the codec | A pivot scan per block; no matches across the pivot |
| Greedy matching with bounded depth | Simple, and search work is limited | Longer matches can be missed |
| Raw 16-bit distances | Simple token coding | Larger output than entropy-coded distances would be expected to give |
| One Huffman table for literals and lengths, canonical codes | Only symbols and code lengths are stored | Three bytes per used symbol in every block |
| CRC32 per block over uncompressed data | Detects accidental decoding errors | Checked only after decoding; no protection against tampering; the directory has no checksum of its own, but its lengths must add up to the header's size and fill the input exactly |
