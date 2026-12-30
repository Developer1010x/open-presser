# Design

## Flow

```mermaid
flowchart LR
    A[Input] --> B[Split into blocks]
    B --> C[LZ77 with lazy matching]
    C --> D[Slots and extra bits, two Huffman tables]
    D --> E{Shorter than the block?}
    E -- yes --> F[Packed block]
    E -- no --> G[Block kept as it is]
    F --> H[Header + directory + payloads]
    G --> H
```

Decompression reads the header and directory, then for each block in turn
either copies it (kept as it is) or decodes it in one pass, checking each
token before carrying it out, and checks the CRC32.

That is format version 2. An archive of version 1 is read by the code that
read it before: tokens of the two parts of a block, split at a pivot, each
checked and then written.

## Modules

| Module | Responsibility |
|--------|----------------|
| `openpresser::compress` | Options and the top-level `compress` |
| `openpresser::decompress` | Top-level `decompress` and size and CRC checks |
| `openpresser::block` | Block splitting, parallel compression, and the one-call forms of coding a block of version 1 |
| `openpresser::codec` | `Encoder` and `Decoder`: one block at a time, in working memory taken once |
| `openpresser::stream` | `ArchiveWriter` and `ArchiveReader`: archives through `Write` and `Read`, one block in memory |
| `openpresser::v2` (crate-private) | The packed block of format version 2: slots, two tables, the one-pass decoder |
| `openpresser::middle_out` (crate-private) | Format version 1 only: pivot selection and the two-part encoding |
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
| `Encoder` | counts, code lengths and the two code tables | 10 K |
| `Decoder` | the two decode tables: 1,024 entries each and room for their second-level tables | 50 K |
| the caller, or a stream type | the block, and its coded form with room for the worst case before it is known to be shorter | 64 K + 384 K |
| a stream type | the directory, 12 bytes for a block | 192 K for 1 GiB |

A `Decoder` that reads a block of format version 1 also holds that block's
tokens (384 K) and that version's table; one that reads only version 2
never takes them. An `Encoder` asked for version 1 takes that version's
tables as well.

Two tests measure it rather than add it up.

- `tests/steady.rs` counts every request for memory. After one first block of
  64 KiB that does not compress, 30 more blocks of different kinds go through
  `Encoder` and `Decoder`, in both kinds of block, with no request at all.
- `tests/memory.rs` follows how many bytes are held at once while a stream is
  written to a file as an archive and read back. For 1 MiB and for 6 MiB the
  most held must be under 4 MiB, and the two must not differ by more than
  64 KiB.

The same run for 1 GiB, made on 30 December 2026 with format version 2
(x86-64 Linux, optimised build, `cargo test --release -p openpresser --test
memory -- --ignored --nocapture`):

| | |
|---|---|
| Stream | 1,073,741,824 bytes, made as it is read: text with stretches that do not compress |
| Archive | 106,014,990 bytes |
| Most held while writing | 2,056,777 bytes |
| Most held while reading | 454,156 bytes |
| Time, writing and reading together | 47 s |

(With format version 1, on 29 December: an archive of 114,050,484 bytes,
1,879,820 bytes held writing and 932,404 reading, 46 s.)

What does grow, slowly: the directory. A reader holds 12 bytes for every
block of the archive it is reading, and `DecodeLimits::max_blocks` bounds
that for an archive from somebody else.

## Container format

Integers are little-endian. The file header and block directory are set out in
the [README](../README.md#file-format). Block payloads follow in directory
order. The header's version byte says how they are laid out.

### Version 2

| Field | Size |
|-------|------|
| Kind: `0` kept as it is, `1` packed | 1 byte |
| The block | the rest |

A block of kind `0` is its bytes, unchanged: as many as its directory entry
says the block holds. Any other kind byte than `0` or `1` is an error.

A directory entry may give a block at most one byte more than its
uncompressed length, and at least one byte. A packed block must be shorter
than its data (a writer keeps the block as it is otherwise); a reader
refuses one that is not.

A block of kind `1`:

| Field | Size |
|-------|------|
| Which of the 286 literal/length symbols have a code: bit `i % 8` of byte `i / 8`, lowest bit first; the last 2 bits are 0 | 36 bytes |
| The same for the 30 distance symbols; the last 2 bits are 0 | 4 bytes |
| The code length, 1 to 15, of each of the `n` symbols that have a code (`n` is the number of bits set in the two maps): literal/length symbols in order, then distance symbols; four bits each, high half of a byte first; a half left over is 0 | ⌈n / 2⌉ bytes |
| Bitstream, most significant bit first, zero-padded to a byte | rest of block |

Codes are canonical, each table for itself. Put the table's symbols in order
of code length, and within one length in order of symbol. The first gets the
code of all zeros, of its length. Each next one gets the code before it plus
one, shifted left by as many bits as its length is longer than the one
before. A code is written with its most significant bit first.

A table may leave bit patterns without a code (such bits in a block are an
error); it may not have more codes than their lengths have room for (the sum
of 2^(15 − length) over its codes is at most 2^15). The end symbol must have
a code. A writer of a block with no copy in it writes no distance symbol at
all; a reader accepts a distance table with codes that are never used. A bit
set in the unused last 2 bits of a map, a code length of 0, and a left-over
half byte that is not 0 are errors.

Literal/length symbols: 0–255 are literal bytes, 256 ends the block, and
257–285 are length slots. A length slot is followed by its extra bits, then a
distance symbol and that slot's extra bits. The slots and their extra bits
are DEFLATE's (RFC 1951, section 3.2.5): lengths 3–258, distances 1–32,768.
Extra bits are written most significant bit first, as everything here is,
which is not DEFLATE's bit order. The encoder here makes no copy shorter than
4 bytes; a reader must take 3. A length of 258 has a slot of its own (285);
a reader also takes it written as slot 284 with all five extra bits set.

A copy must start inside what the block has made so far, and the block must
make exactly the length its directory entry gives. After the end symbol only
the padding of the last byte may follow: fewer than 8 bits, each one 0.
Non-zero padding is an error.

### Version 1

Every block is packed:

| Field | Size |
|-------|------|
| Pivot | u32 |
| Left token count | u32 |
| Huffman table entry count, K | u16 |
| K entries: symbol (u16), code length (u8) | 3K bytes |
| Bitstream, most significant bit first, zero-padded | rest of block |

Symbols 0–255 are literals, 260–514 are match lengths (symbol minus 256) and 515
ends the block. Each match symbol is followed by a 16-bit distance. The
tokens before the left token count make the bytes before the pivot, the rest
the bytes from it on; no copy crosses the pivot.

## Decisions and trade-offs

| Decision | Benefit | Cost |
|----------|---------|------|
| Independent blocks | Parallel compression; one block decoded at a time | No matches across blocks; a table is stored in every block |
| One stream of tokens for a block, no pivot (version 2) | A copy can reach anything before it in the block; no search for a pivot. Counted before it was built: 2 to 3 percent smaller than with the split on text and source code, under half a percent on data that hardly compresses (`docs/BENCH.md`) | The "middle-out" split of version 1 is gone from what is written |
| Lazy matching with bounded depth | About 2 percent smaller than taking the first match | A second search at most positions where a match is found |
| Lengths and distances as slots with extra bits, two Huffman tables (version 2) | 9 to 13 percent smaller on text than plain 16-bit distances | Two tables to store and to build in every block |
| Tables stored as a map of symbols in use and four bits each | At most 198 bytes; 3 bytes a symbol in version 1 | 40 bytes even for a block with two symbols |
| A block that does not compress is kept as it is (version 2) | Such data grows by one byte a block; it is copied, not decoded | One byte in front of every block |
| Decode in one pass, each token checked before it is carried out (version 2) | No list of tokens to keep, check and then write. Together with the table and the checksum, decoding is 2.0 to 2.7 times as fast as version 1 (`docs/BENCH.md`); the share of each was not measured apart | After an error the output held part of a block, and is emptied |
| A decode table in two levels, 1,024 entries and small second tables | Little to fill for each block | A second look-up for codes longer than ten bits |
| CRC32 per block over uncompressed data | Detects accidental decoding errors | Checked only after decoding; no protection against tampering; the directory has no checksum of its own, but its lengths must add up to the header's size and fill the input exactly |
