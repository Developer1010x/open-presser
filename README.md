# OpenPresser

![Rust: from scratch](https://img.shields.io/badge/Rust-from_scratch-000000?logo=rust&logoColor=white) ![Codec: PPMO (middle-out)](https://img.shields.io/badge/Codec-PPMO_(middle--out)-6E40C9) ![Parallel: rayon](https://img.shields.io/badge/Parallel-rayon-DEA584) [![Licence: MIT](https://img.shields.io/badge/Licence-MIT-2EA44F)](LICENSE)

OpenPresser is a from-scratch **lossless compression toolkit** written in Rust,
built around a "middle-out" split-at-pivot codec (PPMO — *Presser Middle-Out*).
Each block picks a pivot and tokenises its two parts independently; both parts
are matched forward in their own LZ history, so decoding is linear in each
part. It ships a reusable compression library, a command-line tool, and a
benchmark harness that scores PPMO against `gzip` using a Weissman-style
metric, with `zstd` shown for comparison.

## How it works

PPMO compresses each block independently, so blocks can be encoded in parallel
with [`rayon`](https://crates.io/crates/rayon):

1. **Block splitting** — the input is split into blocks (default 64 KiB; the
   last one may be shorter).
2. **Pivot selection** — candidate positions every 64 bytes are scored by how
   much LZ matching a window of up to 512 bytes around them yields. The best one
   becomes the pivot (the middle of the block if nothing matches).
3. **LZ matching** — the part before the pivot and the part from the pivot
   onwards are tokenised separately, each front to back, by greedy LZ77 with a
   bounded hash-chain search (`--depth`). Matches are 4–258 bytes long, reach at
   most 32,768 bytes back and never cross the pivot or a block boundary.
4. **Huffman coding** — the left and right token streams are joined and coded
   with one canonical Huffman table per block (codes of at most 15 bits), stored
   in the block. Literals and match lengths are Huffman-coded; match distances
   are written as raw 16-bit values.
5. **Framing & checksums** — a `PPMO` header and block directory precede the
   payloads. One CRC32 covers the first 22 header bytes, and each block has a
   CRC32 of its uncompressed data. The directory has no checksum of its own.

### File format

```
0    4   Magic b"PPMO"
4    1   Version (0x01)
5    1   Flags  (bit0 = parallel)
6    4   u32 LE block count
10   8   u64 LE original size
18   4   u32 LE block size
22   4   u32 LE CRC32 of header bytes 0..22
26  N×12 Block directory: (compressed_len u32, uncompressed_len u32, crc32 u32)
 —    —  Block payloads (concatenated)
```

The byte-level layout of a block payload is described in
[docs/DESIGN.md](docs/DESIGN.md#container-format).

## Project layout

```
crates/
  openpresser/  PPMO codec: blocks, middle-out, LZ, Huffman, framing, inspect/verify
  weissman/     Weissman-score benchmark vs. gzip + zstd
  cli/          `openpresser` command-line front-end
docs/           Requirements and design notes
testdata/      Sample inputs used by the tests (`dickens.txt`) and ad-hoc
               benchmarks (`random.bin`)
```

## Building

```sh
cargo build --release
```

The CLI binary is produced at `target/release/openpresser`.

## CLI usage

```sh
# Compress (tune block size and search depth)
openpresser compress  input.txt  output.ppmo [--block-kb 64] [--depth 32]

# Decompress
openpresser decompress output.ppmo restored.txt

# Inspect archive metadata WITHOUT decompressing the payload
openpresser info       output.ppmo

# Verify integrity: decompress every block and check its CRC32
openpresser verify     output.ppmo

# Benchmark PPMO, gzip and zstd and print a Weissman score
openpresser bench      input.txt [--iters 3]   # average of N timed runs
openpresser score      input.txt               # same, with one timed run
```

The benchmark times compression only. PPMO runs with its default options
(parallel), gzip at the `flate2` default level and zstd at level 3. The score is
`W = (r / r_gzip) × (ln(s / s_gzip) + 1)`, where `r` is the compression ratio and
`s` the throughput of PPMO.

### `info` / `verify`

`openpresser info` parses only the header and block directory, so it reports the
format version, parallel flag, block count, configured block size,
original/compressed sizes, compression ratio and percentage of space saved
without decompressing anything. It does not check the block payloads.

`openpresser verify` performs a complete integrity pass: it decompresses every
block, compares each block's CRC32 against the stored value, and confirms the
reconstructed length matches the header. It keeps only one decoded block at a
time rather than the whole output. It is a check against accidental damage, not tampering: see
[Limitations](#limitations).

`compress`, `decompress`, `verify` and `info` hold one block of the file in
memory at a time, whatever its length: a 1 GiB file is compressed in under
2 MB and restored in under 1 MB (see [docs/DESIGN.md](docs/DESIGN.md#memory)).
`compress` runs on one thread; `--no-parallel` is still accepted and changes
nothing. `bench` and `score` read the file whole.

`compress` and `decompress` do their work in a file of their own, beside the
output, and copy the result into the output only when it is whole. A command
that fails has not touched the output; and the output is written into, not
replaced, so its permissions and links stay. It costs room on the disk for
the result a second time while the command runs. `decompress` to a device or
a pipe writes straight to it.

The input and the output may not be the same file, by any name (the same
path, a link, a second name of the file): the command refuses and changes
nothing. On Windows a second name of a file (a hard link) is not seen.

The last step, the copy into the output, is not done in one stroke. What is
true if it is cut short:

- **The copy fails** (the disk filled up): the file the work was done in is
  the whole result. It is kept, and the error says where it is.
- **The command is killed, or the power goes, during the copy**: the output
  is incomplete. The input is whole, since it is never the output, and the
  file the work was done in is still there, named
  `.openpresser-<number>-<number>.tmp`, beside the output; nothing removes
  it or says so. Run the command again.
- When the copy is done, the command waits until the system says the bytes
  are on the disk before it removes its own file.

## Library usage

```rust
use openpresser::{compress, decompress, inspect, verify, CompressOptions};

let opts = CompressOptions::default();
let compressed = compress(b"hello openpresser", &opts).unwrap();

// Round-trip
let original = decompress(&compressed).unwrap();
assert_eq!(original, b"hello openpresser");

// Cheap metadata (header only)
let meta = inspect(&compressed).unwrap();
println!("{} bytes -> {} bytes", meta.original_size, meta.compressed_size);

// Full integrity check (returns the validated metadata)
verify(&compressed).unwrap();
```

### One block at a time

`compress` and `decompress` take a whole input and give a whole output. For
anything long, or anything that arrives in pieces, there are two more ways in.

**Streams**, for an archive as a file or anything else that can seek:

```rust
use std::io::{Cursor, Read, Write};
use openpresser::{ArchiveReader, ArchiveWriter, CompressOptions};

let plain = b"one block in memory at a time. ".repeat(100);

// The length is given first: the header of an archive holds it.
let output = Cursor::new(Vec::new());
let mut writer = ArchiveWriter::new(output, plain.len() as u64, &CompressOptions::default()).unwrap();
writer.write_all(&plain).unwrap();
let archive = writer.finish().unwrap().into_inner();

let mut back = Vec::new();
ArchiveReader::new(&archive[..]).unwrap().read_to_end(&mut back).unwrap();
assert_eq!(back, plain);
```

These write and read the same archives as `compress` and `decompress`, byte
for byte. `compress_stream` and `decompress_stream` do the loop for you.

A reader takes its input to be the archive and nothing else, and reads to
its end to make sure. For a connection that stays open or carries more after
the archive, make it with `.stopping_at_its_end()`: it then reads exactly the
archive's bytes.

**Blocks**, for a caller with a framing of its own, such as a file transfer
that sends one block and then the next:

```rust
use openpresser::{BlockKind, Decoder, Encoder};

let mut encoder = Encoder::new(32);
let mut decoder = Decoder::new();
let (mut coded, mut back) = (Vec::new(), Vec::new());

for block in [&b"abracadabra abracadabra abracadabra"[..], &[7u8, 1, 9]] {
    let kind = encoder.compress_block(block, &mut coded);
    // Send `kind`, `block.len()` and `coded`. The other side does:
    decoder.decompress_block(kind, &coded, block.len(), &mut back).unwrap();
    assert_eq!(back, block);
}
```

A block that would not get smaller comes back as `BlockKind::Stored`, the
plain bytes as they are, so data that does not compress never grows. Both
types take their working memory at the first block and keep it: a later
block of that length or shorter takes none.

### `CompressOptions`

| Field        | Default | Meaning                                        |
|--------------|---------|------------------------------------------------|
| `block_size` | `65536` | Block size in bytes.                           |
| `max_depth`  | `32`    | Hash-chain entries examined per position.      |
| `parallel`   | `true`  | Compress blocks in parallel via `rayon`. Used by `compress` only: the stream writer and `Encoder` take one block at a time. |

The first chain entry examined is the current position itself, so a depth of 0 or
1 finds no matches.

### Input from somebody else

`decompress`, `verify`, `inspect` and `block::decompress_block` answer any
input with `Ok` or `Err`. An archive says how large it is, and that number is
the sender's, so the caller sets how much one archive may take:

```rust
use openpresser::{compress, decompress_with_limits, DecodeLimits, EngineError};

let received = compress(b"abc", &Default::default()).unwrap();

// The largest block and the largest archive, both as decoded,
// and the most blocks one archive may have.
let limits = DecodeLimits::new(64 * 1024, 10 * 1024 * 1024).with_max_blocks(4096);
match decompress_with_limits(&received, &limits) {
    Ok(bytes) => { /* use them */ }
    Err(EngineError::LimitExceeded) => { /* larger than allowed */ }
    Err(_) => { /* not a valid archive */ }
}
```

`decompress` and `verify` use `DecodeLimits::default()`: 16 MiB a block,
1 GiB an archive, and about a million blocks. `DecodeLimits::UNLIMITED` is for input the caller made or
trusts; the command line tool uses it. No error carries anything read from
the input.

## Limitations

- The decoder checks everything it reads, and has been fuzzed for an hour on
  each of five targets with no finding ([docs/FUZZING.md](docs/FUZZING.md)).
  That is evidence, not proof. For archives from somebody else, set
  `DecodeLimits`.
- A valid archive can expand a great deal, and every block costs a table of
  32,768 entries to decode, however small the block. Set `DecodeLimits` for
  input from somebody else.
- A block size must be between 1 byte and 4 GiB less one byte: the header
  holds it in 32 bits. `compress` refuses anything else.

## Testing & benchmarks

```sh
cargo test --all                                   # unit, round-trip and documentation tests
cargo test -p openpresser --no-default-features    # the library without its threads
cargo bench -p openpresser                         # criterion micro-benchmarks
```

The tests read `testdata/dickens.txt` from the repository and fail when it
is missing. CI (`.github/workflows/ci.yml`) runs formatting, clippy, the
tests on Linux, macOS and Windows, a `cargo check` on Rust 1.88, a check
that the library crate does not print, and one minute of fuzzing for each
target. How to fuzz for longer, and what the runs so far found, is in
[docs/FUZZING.md](docs/FUZZING.md).

## Documentation

- [Requirements](docs/REQUIREMENTS.md)
- [Design](docs/DESIGN.md)
- [Fuzzing](docs/FUZZING.md)
- [How PPMO compares with gzip and zstd](docs/BENCH.md)

## Licence

MIT, see [LICENSE](LICENSE).

---

Built by **S. Prajwall Narayana** · [Portfolio](https://sprajwallnarayana.vercel.app) · [GitHub](https://github.com/Developer1010x)
