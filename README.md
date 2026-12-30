# OpenPresser

![Rust: from scratch](https://img.shields.io/badge/Rust-from_scratch-000000?logo=rust&logoColor=white) ![Codec: PPMO (middle-out)](https://img.shields.io/badge/Codec-PPMO_(middle--out)-6E40C9) ![Parallel: rayon](https://img.shields.io/badge/Parallel-rayon-DEA584) [![Licence: MIT](https://img.shields.io/badge/Licence-MIT-2EA44F)](LICENSE)

OpenPresser is a from-scratch **lossless compression toolkit** written in Rust,
built around the PPMO codec (*Presser Middle-Out*): independent blocks, LZ77
matching and Huffman coding. The name is from the first version of the
format, which split each block at a pivot and coded the two parts apart; the
current version codes a block as one stream ([why](#how-it-works)), and still
reads the first. It ships a reusable compression library, a command-line tool, and a
benchmark harness that scores PPMO against `gzip` using a Weissman-style
metric, with `zstd` shown for comparison.

## How it works

PPMO compresses each block independently, so blocks can be encoded in parallel
with [`rayon`](https://crates.io/crates/rayon):

1. **Block splitting** — the input is split into blocks (default 64 KiB; the
   last one may be shorter). Nothing in one block refers to another.
2. **LZ matching** — each block is tokenised front to back by LZ77 with a
   bounded hash-chain search (`--depth`). Before a match is taken the next
   position is tried too, and a longer match there wins (lazy matching).
   Matches are 4–258 bytes long, reach at most 32,768 bytes back and never
   cross a block boundary.
3. **Huffman coding** — match lengths and distances are each written as a
   slot and some extra bits, as DEFLATE does. Literal bytes and length slots
   share one canonical Huffman table; distance slots have a second one. Both
   are stored in the block (codes of at most 15 bits).
4. **Kept as it is** — a block that would not get shorter is stored
   unchanged. Data that does not compress grows by one byte a block.
5. **Framing & checksums** — a `PPMO` header and block directory precede the
   payloads. One CRC32 covers the first 22 header bytes, and each block has a
   CRC32 of its uncompressed data. The directory has no checksum of its own.

This is format version 2. Version 1 split every block at a "pivot" and coded
the two parts apart (the "middle-out" of the name), and wrote distances as
plain 16 bits. A count made before version 2 was built put the cost of the
split at 2 to 3 percent of the size on text and source code, and under half
a percent on data that hardly compresses; and it cost a search for the pivot
in every block ([docs/BENCH.md](docs/BENCH.md)). So version 2 has no pivot. Archives of
version 1 are still read by everything here, and `compress_v1` still writes
them.

### File format

A `PPMO` header of 26 bytes, a block directory of 12 bytes a block, then the
block payloads. The byte layout of both versions is in
[docs/FORMAT.md](docs/FORMAT.md).

## Project layout

```
crates/
  openpresser/  PPMO codec: blocks, LZ, Huffman, framing, streams, inspect/verify
  weissman/     Weissman-score benchmark vs. gzip + zstd
  cli/          `openpresser` command-line front-end
docs/           Requirements and design notes
testdata/       Sample inputs used by the tests (`dickens.txt`), ad-hoc
                benchmarks (`random.bin`), kept archives (`golden/`) and
                test vectors of the format (`vectors/`)
scripts/        A reference decoder written from docs/FORMAT.md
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
memory at a time, whatever its length: a 1 GiB stream is compressed in about
2 MB and restored in under half a megabyte (see
[docs/DESIGN.md](docs/DESIGN.md#memory)).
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

These write and read the same archives as `compress` and `decompress` (the
flag in the header that says whether `compress` ran on several threads
differs, and the header CRC with it; every other byte is the same, and both
archives decode to the same plain bytes). `compress_stream` and
`decompress_stream` do the loop for you.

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

More options may be added, so build them from the default:
`CompressOptions::default().with_block_size(256 * 1024)`.

The first chain entry examined is the current position itself, so a depth of 0 or
1 finds no matches.

### Input from somebody else

`decompress`, `verify`, `inspect` and `Decoder` answer any input with `Ok` or
`Err`. An archive says how large it is, and that number is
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

- **No protection against tampering.** CRC32 finds accidental damage. Anyone
  who can change an archive can change its checksums with it, and the block
  directory has no checksum of its own. Sign or encrypt outside the format.
- **Input from somebody else needs limits.** A packed block can stand for about
  a thousand times its own length, so set `DecodeLimits`. A block of format
  version 1 is decoded through a list of tokens several times its size.
- The decoder has been fuzzed for an hour on each of five targets with no
  finding, both for format version 1 and, on 30 December 2026, for version 2
  ([docs/FUZZING.md](docs/FUZZING.md)). That is evidence, not proof.
- **Size and speed.** With the default 64 KiB blocks, archives of text and
  source code are 4 to 7 percent larger than `gzip -6` makes them, and
  decoding is slower than gzip's ([docs/BENCH.md](docs/BENCH.md)). Every block
  starts with nothing to copy from; larger blocks (`--block-kb 256`) close most
  of the gap in size.
- **Streams need the length and a seekable output.** `ArchiveWriter` is told
  the input's length at the start and fills in the block directory at the end.
  It compresses on one thread. For a pipe of unknown length, use `Encoder` and
  a framing of your own.
- An archive holds one input, with no file names, times or permissions.
- A block size must be between 1 byte and 4 GiB less one byte: the header
  holds it in 32 bits. `compress` refuses anything else.
- This is a 0.x library: the Rust API may change between minor versions.

## Testing & benchmarks

```sh
cargo test --all                                   # unit, round-trip and documentation tests
cargo test -p openpresser --no-default-features    # the library without its threads
cargo bench -p openpresser                         # criterion micro-benchmarks
```

The tests read `testdata/dickens.txt` from the repository and fail when it
is missing. CI (`.github/workflows/ci.yml`) runs formatting, clippy, the
tests on Linux, macOS and Windows, a `cargo check` on Rust 1.88,
`cargo deny check`, the reference decoder, a check that the library crate does
not print, and one minute of fuzzing for each
target. How to fuzz for longer, and what the runs so far found, is in
[docs/FUZZING.md](docs/FUZZING.md).

## Documentation

- [Requirements](docs/REQUIREMENTS.md)
- [Design](docs/DESIGN.md)
- [Format](docs/FORMAT.md)
- [Fuzzing](docs/FUZZING.md)
- [Changelog](CHANGELOG.md)
- [Security](SECURITY.md)
- [How PPMO compares with gzip and zstd](docs/BENCH.md)

## Licence

MIT, see [LICENSE](LICENSE).

---

Built by **S. Prajwall Narayana** · [Portfolio](https://sprajwallnarayana.vercel.app) · [GitHub](https://github.com/Developer1010x)
