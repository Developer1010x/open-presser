# The PPMO format

This is enough to write a decoder without reading the Rust. It covers format
versions 1 and 2. `scripts/ppmo-reference-decoder.py` is a decoder written
from this page, and `testdata/vectors/` holds archives to try one on.

How a writer chooses matches and code lengths is not part of the format. Any
choice that obeys the rules below is a valid archive.

## Conventions

- Integers of more than one byte are **little-endian**.
- Bit streams are read **most significant bit first**: the first bit is bit 7
  of the first byte. A number of `n` bits in a stream (a code, extra bits, a
  distance) has its most significant bit first. This is not DEFLATE's order.
- "Refuse" means: report an error, and give out nothing of that block.
- CRC32 is the common one (IEEE 802.3, as in zlib and `java.util.zip.CRC32`):
  reflected polynomial `0xEDB88320`, initial value `0xFFFFFFFF`, final XOR
  `0xFFFFFFFF`. The CRC32 of the ASCII bytes `123456789` is `0xCBF43926`.

## Archive

An archive is a header of 26 bytes, a block directory, and the block payloads,
with nothing before, between or after.

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | Magic: `50 50 4D 4F` (`PPMO`) |
| 4 | 1 | Version: 1 or 2 |
| 5 | 1 | Flags |
| 6 | 4 | Block count, `N` (u32) |
| 10 | 8 | Original size in bytes (u64) |
| 18 | 4 | Block size in bytes (u32) |
| 22 | 4 | CRC32 of bytes 0 to 21 |
| 26 | 12 × N | Block directory |
| 26 + 12 × N | | Block payloads, in directory order |

Flags: bit 0 says the writer was asked to compress on several threads. It
changes nothing about how the archive is read. Bits 1 to 7 are reserved for
later features: in a version 2 archive they are 0, and a reader refuses a
version 2 header that has any of them set. A version 1 reader accepts any
flag byte: no bit above bit 0 ever meant anything in version 1 archives.

A directory entry:

| Size | Field |
|---|---|
| 4 | Compressed length: bytes of this block's payload (u32) |
| 4 | Uncompressed length: bytes of the block after decoding (u32) |
| 4 | CRC32 of the block's uncompressed bytes |

The original input is the uncompressed blocks, joined. Each block is decoded
on its own: nothing in one refers to another. The directory has no checksum of
its own.

An empty input is an archive of 26 bytes: block count 0, original size 0, any
block size but 0, no directory and no payloads. No block is ever empty.

### Refuse the archive when

Header:

1. There are fewer than 26 bytes.
2. The magic is wrong.
3. The version is neither 1 nor 2.
4. The CRC32 of bytes 0 to 21 does not match.
5. The block size is 0.
5a. The version is 2 and any flag bit above bit 0 is set.

Directory (checked before any block is decoded):

6. The input ends before the 12 × N bytes of the directory.
7. An entry other than the last has an uncompressed length that is not the
   block size.
8. The last entry has an uncompressed length of 0, or more than the block
   size.
9. An entry has an impossible compressed length, where `n` is its
   uncompressed length. Version 2: 0, or more than `n + 1`. Version 1: more
   than `1560 + 4 × n` (there is no lower bound here; a short block fails when
   it is decoded).
10. The uncompressed lengths do not add up to the original size. So with block
    count 0 the original size must be 0.
11. The bytes after the directory are fewer, or more, than the sum of the
    compressed lengths.

Each block:

12. The payload breaks a rule below.
13. The decoded block is not exactly its uncompressed length.
14. The CRC32 of the decoded block does not match its entry.

A reader may also refuse an archive that is larger than it wants to handle.
That is its own policy, not part of the format. The numbers in the header are
the sender's: do not take memory on their word alone. The largest block of a
valid archive is the smaller of the block size and the original size. This
library by default refuses a block over 16 MiB, an original size over 1 GiB
and more than 2^20 blocks.

## Canonical Huffman codes

Both versions use them. A code table is given as a set of symbols, each with a
code length from 1 to 15. The codes follow from the lengths:

1. Put the symbols in order of code length, and within one length in order of
   symbol.
2. The first symbol gets the code 0, written in as many bits as its length.
3. Each next symbol gets the previous code plus 1, then shifted left by its
   length minus the previous length.

The lengths must have room for their codes: the sum of `2^(15 - length)` over
the table must be at most `2^15` (32,768). **Refuse** a table with a larger
sum. A smaller sum is allowed: some bit patterns then have no code, and a
block is refused if its stream holds one.

A table with a single symbol gives it a length (a writer uses 1, so its code is
the single bit `0`; a reader takes any length from 1 to 15).

A decoder that reads past the end of the stream must refuse: a code is only
valid when all of its bits are in the stream.

## Version 2 block

The payload is one byte for the kind of block, then the block.

| Kind | Meaning |
|---|---|
| 0 | Stored: the bytes of the block, unchanged |
| 1 | Packed |

**Refuse** any other kind, a stored block whose length after the kind byte is
not the uncompressed length, and a packed block whose length after the kind
byte is **not less than** the uncompressed length.

A packed block:

| Size | Field |
|---|---|
| 36 | Literal/length map: which of symbols 0 to 285 have a code |
| 4 | Distance map: which of symbols 0 to 29 have a code |
| ⌈c / 2⌉ | Code lengths, 4 bits each, where `c` is the number of bits set in both maps |
| the rest | Token stream |

In a map, symbol `i` is bit `i % 8` of byte `i / 8`, **lowest bit first** (the
one place where this format counts from the low end). The code lengths are
those of the literal/length symbols that have a code, in order of symbol,
then those of the distance symbols, in order of symbol. The first length of a
byte is its high half. If `c` is odd, the low half of the last byte is 0.

**Refuse** when:

- the block is shorter than the 40 bytes of the maps, or than the maps and the
  code lengths;
- bit 286 or 287 of the literal/length map is set, or bit 30 or 31 of the
  distance map;
- a code length is 0;
- the lengths of either table have no room for their codes (see above);
- symbol 256 has no code;
- `c` is odd and the unused half byte is not 0.

The two tables are separate: each has its own canonical codes. A writer of a
block with no copy in it writes no distance symbol at all (its distance map is
all zero); a reader accepts a distance table whose codes are never used, since
nothing in the token stream reaches for one.

### Tokens

Repeat: read one literal/length symbol.

- 0 to 255: output that byte.
- 256: the block ends.
- 257 to 285: a copy. Read the length slot's extra bits; then one distance
  symbol (with the distance table) and that slot's extra bits.

`length = base + extra`, and the same for the distance.

Length slots (symbol: base, extra bits):

| | | | | | |
|---|---|---|---|---|---|
| 257: 3, 0 | 258: 4, 0 | 259: 5, 0 | 260: 6, 0 | 261: 7, 0 | 262: 8, 0 |
| 263: 9, 0 | 264: 10, 0 | 265: 11, 1 | 266: 13, 1 | 267: 15, 1 | 268: 17, 1 |
| 269: 19, 2 | 270: 23, 2 | 271: 27, 2 | 272: 31, 2 | 273: 35, 3 | 274: 43, 3 |
| 275: 51, 3 | 276: 59, 3 | 277: 67, 4 | 278: 83, 4 | 279: 99, 4 | 280: 115, 4 |
| 281: 131, 5 | 282: 163, 5 | 283: 195, 5 | 284: 227, 5 | 285: 258, 0 | |

A length of 258 is symbol 285. A reader also takes it written as symbol 284
with extra bits 31.

Distance slots (symbol: base, extra bits):

| | | | | | |
|---|---|---|---|---|---|
| 0: 1, 0 | 1: 2, 0 | 2: 3, 0 | 3: 4, 0 | 4: 5, 1 | 5: 7, 1 |
| 6: 9, 2 | 7: 13, 2 | 8: 17, 3 | 9: 25, 3 | 10: 33, 4 | 11: 49, 4 |
| 12: 65, 5 | 13: 97, 5 | 14: 129, 6 | 15: 193, 6 | 16: 257, 7 | 17: 385, 7 |
| 18: 513, 8 | 19: 769, 8 | 20: 1025, 9 | 21: 1537, 9 | 22: 2049, 10 | 23: 3073, 10 |
| 24: 4097, 11 | 25: 6145, 11 | 26: 8193, 12 | 27: 12289, 12 | 28: 16385, 13 | 29: 24577, 13 |

So a length is 3 to 258 and a distance 1 to 32,768.

A copy takes `length` bytes starting `distance` bytes back from the end of
what the block has produced, one byte at a time, so a copy longer than its
distance repeats the bytes it is making.

**Refuse** when:

- the stream holds a pattern that is no code of the table, or ends inside a
  code or extra bits, or before symbol 256;
- a length symbol is met and the distance table has no code for what follows
  (always so when it is empty);
- a distance is more than the number of bytes produced in this block;
- a literal or a copy would make more than the uncompressed length;
- symbol 256 comes before the uncompressed length is reached;
- 8 or more bits are left in the stream after symbol 256;
- any of the fewer than 8 bits left after symbol 256 is not 0.

Those last bits are padding. A writer sets them to 0, and a reader refuses a
non-zero one: the same block could otherwise be written more than one way.

## Version 1 block

The payload has no kind byte. Every block is packed, in two parts: the bytes
before the **pivot** and the bytes from it on. The two parts are tokenised
apart, and no copy reaches from the second into the first.

| Size | Field |
|---|---|
| 4 | Pivot: how many bytes the left part makes (u32) |
| 4 | Left token count: how many tokens belong to the left part (u32) |
| 2 | Number of table entries, `K` (u16) |
| 3 × K | Entries: symbol (u16), code length (u8) |
| the rest | Token stream: the left tokens, then the right tokens, then symbol 515 |

There is one table. Its entries may come in any order (a writer lists them in
canonical order). Symbols:

| Symbol | Meaning |
|---|---|
| 0 to 255 | Literal byte |
| 256 to 514 | A copy of `symbol - 256` bytes, followed in the stream by a plain 16-bit distance |
| 515 | End of the block |

Lengths here are not slots and there are no extra bits. A copy is 4 to 258
bytes long (symbols 260 to 514); symbols 256 to 259 may be in a table but no
token may use them. A literal and a copy each count as one token; symbol 515
is not counted.

**Refuse** when:

- the payload is shorter than 10 bytes, or than its table;
- the pivot is more than the uncompressed length;
- `K` is 0 or more than 516;
- a symbol is more than 515 or listed twice, or a code length is 0 or more
  than 15;
- the lengths have no room for their codes, or symbol 515 is not listed;
- the stream holds a pattern that is no code, or ends inside a code or a
  distance, or before symbol 515;
- there are more tokens than the uncompressed length;
- 8 or more bits are left after symbol 515 (fewer are padding, not looked at);
- the left token count is more than the number of tokens;
- a copy is shorter than 4, has distance 0, or reaches further back than the
  bytes its own part has produced;
- the left tokens do not make exactly the pivot's number of bytes, or the
  right tokens exactly the rest.

A writer makes no distance over 32,768, but a reader takes any distance up to
65,535 that stays inside its part.

Either part may be empty (pivot 0 or pivot equal to the length).

## Worked example

The input is `abcd` twenty times, 80 bytes, with block size 65536. These are
`testdata/vectors/v2-abcd.ppmo` and `v1-abcd.ppmo`.

### Version 2, 86 bytes

```
header     50 50 4d 4f 02 00 01 00 00 00 50 00 00 00 00 00 00 00 00 00 01 00
           79 ca 77 77
directory  30 00 00 00  50 00 00 00  2c 7f 57 a4
kind       01
lit map    00 00 00 00 00 00 00 00 00 00 00 00 1e 00 00 00 00 00
           00 00 00 00 00 00 00 00 00 00 00 00 00 00 01 00 20 00
dist map   08 00 00 00
lengths    33 33 22 10
tokens     97 76 40
```

The maps name literals 97 to 100 (`a` to `d`), symbols 256 and 277, and
distance symbol 3. The lengths are 3, 3, 3, 3, 2, 2 and then 1, and a half
byte of 0.

Codes: 256 = `00`, 277 = `01`, `a` = `100`, `b` = `101`, `c` = `110`,
`d` = `111`; distance symbol 3 = `0`.

```
100 101 110 111   a b c d
01 1001           symbol 277: length 67 + 9 = 76
0                 distance symbol 3: distance 4, no extra bits
00                end
000               padding
```

### Version 1, 72 bytes

```
header       50 50 4d 4f 01 00 01 00 00 00 50 00 00 00 00 00 00 00 00 00 01 00
             1b 17 f1 9d
directory    22 00 00 00  50 00 00 00  2c 7f 57 a4
pivot        04 00 00 00
left tokens  04 00 00 00
K            06 00
table        63 00 02  64 00 02  61 00 03  62 00 03  48 01 03  03 02 03
tokens       94 65 1c 00 09 c0
```

Codes: `c` = `00`, `d` = `01`, `a` = `100`, `b` = `101`, 328 = `110`,
515 = `111`.

```
100 101 00 01            left part: a b c d
100 101 00 01            right part: a b c d
110 0000000000000100     symbol 328: 72 bytes, distance 4
111                      end
000000                   padding
```
