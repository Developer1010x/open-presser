# Measuring PPMO

A repeatable way to answer the question *"did a change help or hurt?"* on
this codec. The `openpresser measure` subcommand compresses and decompresses
a fixed set of corpora, times each, and prints a markdown table.

The numbers are machine-specific. **Compare deltas between runs on the same
host, not absolute values across different hosts.**

## Reproduce

Build the CLI in release mode and run `measure`:

```sh
cargo build --release -p openpresser-cli
./target/release/openpresser measure --iters 5 \
    testdata/dickens.txt testdata/random.bin
```

`--iters N` averages each measurement over `N` runs (default `3`); any
positional file is added to the corpus list on top of four built-in
synthetic shapes (text, random, zeros). Omit the file paths to run the
synthetic-only subset, which is deterministic on any host.

## What is measured

| Column            | How it is computed                                       |
|-------------------|----------------------------------------------------------|
| `Bytes`           | Length of the input corpus                               |
| `Packed`          | Length of the compressed output                          |
| `Ratio`           | `Bytes / Packed`, higher is better                       |
| `Compress MB/s`   | `Bytes / avg(compress wall time)`; `1 MB = 2²⁰ bytes`    |
| `Decompress MB/s` | `Bytes / avg(decompress wall time)`; `1 MB = 2²⁰ bytes`  |

Compression uses `CompressOptions::default()`; decompression uses
`DecodeLimits::UNLIMITED`. A single untimed warm-up precedes each timed
batch so a cold instruction cache does not skew the first iteration.

## Corpora

| Label                  | What it is                                           |
|------------------------|------------------------------------------------------|
| `synthetic/text-64k`   | 64 KiB of a short English passage repeated          |
| `synthetic/text-256k`  | The same passage padded to 256 KiB                   |
| `synthetic/random-64k` | 64 KiB of SplitMix64 bytes (incompressible)          |
| `synthetic/zeros-64k`  | 64 KiB of `0x00`                                     |
| `dickens.txt`          | 771 600 bytes of real English prose (if available)   |
| `random.bin`           | 65 536 bytes of random bytes (if available)          |

The two text synthetics show the LZ77 ceiling on a maximally repetitive
input. The two random rows should land within ~1 % of each other; a gap
there is a sign that `synthetic/random-64k` has drifted from being
actually random.

## Example run

Captured on an Apple Silicon laptop on 2026-12-30 at commit
`feat/prajwall-measurement-harness`, which wrote format
version 1 (the sizes and speeds of version 2 are in `docs/BENCH.md`):

```
# PPMO measurement

`openpresser measure --iters 5` on 6 corpora. Each row is the average of 5 runs;
numbers are machine-specific — compare deltas between runs on the same host,
not absolute values.

| Corpus | Bytes | Packed | Ratio | Compress MB/s | Decompress MB/s |
|---|---:|---:|---:|---:|---:|
| synthetic/text-64k | 65536 | 915 | 71.6240× | 7.55 | 226.00 |
| synthetic/text-256k | 262144 | 3581 | 73.2041× | 45.24 | 353.74 |
| synthetic/random-64k | 65536 | 66384 | 0.9872× | 7.51 | 164.18 |
| synthetic/zeros-64k | 65536 | 607 | 107.9671× | 18.91 | 341.64 |
| dickens.txt | 771600 | 349257 | 2.2093× | 40.07 | 157.33 |
| random.bin | 65536 | 66383 | 0.9872× | 7.36 | 159.27 |
```

### Reading the output

* `text-64k` throughput is noticeably lower than `text-256k`'s even though
  both are the same passage. The default block size is 64 KiB, so
  `text-64k` is one block and `text-256k` is four, which the `parallel`
  feature compresses on several threads. The 256 KiB row and the Dickens
  row are the ones a change should be judged against.
* `random-64k` and `random.bin` should be within ~1 % of each other. A ratio
  below 0.98× on a random input is a bug (the header is growing faster than
  the payload); a ratio above 1.02× is also a bug (the codec is finding
  structure that is not there, usually a broken generator).
* `zeros-64k` is the extreme-compressibility sanity row. It should produce a
  small, bounded packed size (one short run match).

## When to re-run

* Before and after any change inside the hot path
  (`block`, `lz`, `huffman`, `middle_out`, `compress`, `decompress`).
* Before publishing a new version to crates.io, with the result pasted into
  the release notes.
* After upgrading the Rust toolchain or the `rayon` dependency.

A change that moves `Compress MB/s` or `Decompress MB/s` on a stable row by
more than ~5 % without changing the ratio is worth a one-line commit
message explaining which part of the pipeline got faster or slower.

## Against gzip and zstd

`openpresser measure --compare` measures the same way and adds, for every
corpus, a row for PPMO on one thread, one for gzip at level 6 and one for
zstd at level 3. It also builds in a log and a file of JSON records of about
1 MiB each. `docs/BENCH.md` holds the tables made with it, the files they
were made on, and what they are compared with.

## What this harness does *not* do

* Statistical significance. A three-iteration average is a smoke test, not
  a p-value; for a real regression hunt, use `cargo bench` with Criterion
  (the `benches/compression.rs` harness), which reports confidence
  intervals and keeps a rolling baseline.
* Cross-codec comparison, unless asked: `measure --compare` (above) adds
  gzip and zstd. `openpresser score <file>` and `openpresser bench <file>`
  give the Weissman score for one file.
* Peak compression ratio. The subcommand uses the default
  `CompressOptions`; the best ratio comes from tuning `max_depth` and
  `block_size`, which is a tuning exercise, not a measurement one.
