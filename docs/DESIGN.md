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
| `openpresser::block` | Block splitting, block payload, parallel compression |
| `openpresser::middle_out` (crate-private) | Pivot selection and the two-part encoding |
| `openpresser::lz` | Hash chain, tokenising and detokenising |
| `openpresser::huffman` | Length-limited canonical Huffman codes and bit I/O |
| `openpresser::format` | Header, block directory and CRC32 |
| `openpresser::info` | `inspect` and `verify` |
| `weissman` | Benchmarks and score |
| `cli` | The `openpresser` commands |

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
