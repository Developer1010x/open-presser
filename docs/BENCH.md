# How PPMO compares

How small PPMO makes things and how fast, next to gzip and zstd, on one fixed
set of files. This is the yardstick for B13 (version 2 of the codec): the
table below is the state before it, and every change is measured against it.

## How to make these numbers

```sh
scripts/bench-corpus                 # makes the files, in target/bench-corpus/
cargo build --release -p openpresser-cli
C=target/bench-corpus
./target/release/openpresser measure --compare --iters 3 \
    testdata/dickens.txt $C/source.tar $C/docs.tar $C/source.tar.gz
```

The numbers depend on the machine. Compare the rows of one run with each
other, and a run with another run on the same machine. Never compare runs
made on different machines.

## The files

| Corpus | What it is | Where it comes from |
|---|---|---|
| `synthetic/text-64k` | one short English passage, repeated to 64 KiB | made by the tool |
| `synthetic/random-64k` | 64 KiB that do not compress | made by the tool |
| `synthetic/zeros-64k` | 64 KiB of one value | made by the tool |
| `synthetic/log-1m` | 1 MiB of lines as a server writes them | made by the tool |
| `synthetic/json-1m` | 1 MiB of JSON records | made by the tool |
| `dickens.txt` | 771,600 bytes of English prose | `testdata/` |
| `source.tar` | a tree of Rust source, 5.7 MB | open-play's `crates/` at a fixed commit |
| `docs.tar` | a set of documents, 5.0 MB (Markdown, and pictures that are compressed already) | open-play's `docs/` at the same commit |
| `source.tar.gz` | `source.tar` after gzip: data that is compressed already | made by the script |

The job card asks for photos and a zip file too. Neither repository holds a
set of photos that can be given out, so there is none here. `source.tar.gz`
and `synthetic/random-64k` stand for the kind they belong to: data with
nothing left to find in it.

The first three files are small and extreme: they show the best and the worst
a codec can do, not what it does on a file somebody has. The last six are the
ones to judge by.

## The codecs

| Row | What it is |
|---|---|
| `ppmo` | `compress` with its default options, which uses the threads the machine has |
| `ppmo 1 thread` | the same with `parallel` off |
| `gzip -6` | gzip at its default level, through the `flate2` crate, one thread |
| `zstd -3` | zstd at its default level, through the `zstd` crate, one thread |

gzip and zstd run on one thread, so **`ppmo 1 thread` is the row to compare
with them.** It is also what a caller gets that codes one block at a time, as
a file transfer does.

## Before B13: format version 1

Made on 30 December 2026, on the branch `feat/bhavana-b13-codec-v2` before any
change to the codec (the code of B12), x86-64 Linux, 8 cores, optimised build,
`--iters 3`. Other programs were running on the machine (load about 2), so the
speeds are rough; the sizes are exact.

| Corpus | Codec | Bytes | Packed | Ratio | Compress MB/s | Decompress MB/s |
|---|---|---:|---:|---:|---:|---:|
| synthetic/text-64k | ppmo | 65536 | 915 | 71.6240× | 7.81 | 56.00 |
| synthetic/text-64k | ppmo 1 thread | 65536 | 915 | 71.6240× | 10.49 | 57.40 |
| synthetic/text-64k | gzip -6 | 65536 | 409 | 160.2347× | 93.50 | 435.43 |
| synthetic/text-64k | zstd -3 | 65536 | 130 | 504.1231× | 265.55 | 1855.48 |
| synthetic/random-64k | ppmo | 65536 | 66384 | 0.9872× | 3.68 | 28.36 |
| synthetic/random-64k | ppmo 1 thread | 65536 | 66384 | 0.9872× | 4.44 | 29.58 |
| synthetic/random-64k | gzip -6 | 65536 | 65569 | 0.9995× | 17.56 | 1766.24 |
| synthetic/random-64k | zstd -3 | 65536 | 65545 | 0.9999× | 630.62 | 3009.44 |
| synthetic/zeros-64k | ppmo | 65536 | 607 | 107.9671× | 27.92 | 80.89 |
| synthetic/zeros-64k | ppmo 1 thread | 65536 | 607 | 107.9671× | 22.28 | 80.68 |
| synthetic/zeros-64k | gzip -6 | 65536 | 96 | 682.6667× | 201.25 | 1060.29 |
| synthetic/zeros-64k | zstd -3 | 65536 | 19 | 3449.2632× | 892.78 | 1230.29 |
| synthetic/log-1m | ppmo | 1048576 | 217928 | 4.8116× | 18.87 | 47.46 |
| synthetic/log-1m | ppmo 1 thread | 1048576 | 217928 | 4.8116× | 5.65 | 53.84 |
| synthetic/log-1m | gzip -6 | 1048576 | 161666 | 6.4861× | 14.21 | 204.80 |
| synthetic/log-1m | zstd -3 | 1048576 | 194588 | 5.3887× | 110.61 | 419.20 |
| synthetic/json-1m | ppmo | 1048576 | 229773 | 4.5635× | 18.95 | 51.46 |
| synthetic/json-1m | ppmo 1 thread | 1048576 | 229773 | 4.5635× | 5.66 | 49.88 |
| synthetic/json-1m | gzip -6 | 1048576 | 193781 | 5.4111× | 13.45 | 174.72 |
| synthetic/json-1m | zstd -3 | 1048576 | 215973 | 4.8551× | 119.10 | 420.51 |
| dickens.txt | ppmo | 771600 | 349257 | 2.2093× | 14.46 | 35.30 |
| dickens.txt | ppmo 1 thread | 771600 | 349257 | 2.2093× | 4.07 | 37.17 |
| dickens.txt | gzip -6 | 771600 | 292777 | 2.6355× | 6.99 | 106.57 |
| dickens.txt | zstd -3 | 771600 | 285577 | 2.7019× | 58.14 | 304.43 |
| source.tar | ppmo | 5672960 | 1754677 | 3.2331× | 21.24 | 45.34 |
| source.tar | ppmo 1 thread | 5672960 | 1754677 | 3.2331× | 5.10 | 40.23 |
| source.tar | gzip -6 | 5672960 | 1365574 | 4.1543× | 12.87 | 160.08 |
| source.tar | zstd -3 | 5672960 | 1339005 | 4.2367× | 94.19 | 381.15 |
| docs.tar | ppmo | 5017600 | 3899558 | 1.2867× | 17.33 | 33.93 |
| docs.tar | ppmo 1 thread | 5017600 | 3899558 | 1.2867× | 4.41 | 33.26 |
| docs.tar | gzip -6 | 5017600 | 3702588 | 1.3552× | 11.56 | 127.89 |
| docs.tar | zstd -3 | 5017600 | 3749340 | 1.3383× | 110.01 | 983.24 |
| source.tar.gz | ppmo | 1346823 | 1363828 | 0.9875× | 13.89 | 30.89 |
| source.tar.gz | ppmo 1 thread | 1346823 | 1363828 | 0.9875× | 4.26 | 30.42 |
| source.tar.gz | gzip -6 | 1346823 | 1347006 | 0.9999× | 14.56 | 1448.44 |
| source.tar.gz | zstd -3 | 1346823 | 1346862 | 1.0000× | 830.68 | 1972.06 |

### What it says

For the five files that are like real ones, PPMO on one thread against gzip:

| Corpus | PPMO size against gzip | against zstd | PPMO 1 thread, compress against gzip | decompress against gzip |
|---|---:|---:|---:|---:|
| synthetic/log-1m | +34.8% | +12.0% | 0.40× | 0.26× |
| synthetic/json-1m | +18.6% | +6.4% | 0.42× | 0.29× |
| dickens.txt | +19.3% | +22.3% | 0.58× | 0.35× |
| source.tar | +28.5% | +31.0% | 0.40× | 0.25× |
| docs.tar | +5.3% | +4.0% | 0.38× | 0.26× |

- **Size.** PPMO's output is 5 to 35 percent larger than gzip's on every one
  of them, and larger than zstd's.
- **Compressing**, on one thread: 40 to 60 percent of gzip's speed, and 14
  to 25 times slower than zstd.
- **Decompressing**: three to four times slower than gzip.
- **Data that does not compress** grows by 1.3 percent (`source.tar.gz`,
  `synthetic/random-64k`), where gzip and zstd add almost nothing.
- With the machine's threads PPMO compresses faster than gzip on the larger
  files. That is the threads, not the codec.

So as it stands, version 1 is behind gzip on all three counts. That is the
gap B13 has to close, or to say that it cannot.

## Targets for version 2

**Proposed by the author of B13, on 30 December 2026. Not yet agreed with the
maintainer.** The job card asks for them to be agreed before the codec is
changed; the work went on with these written down, and they stand to be
changed.

All on one thread, on the five files that are like real ones, on the same
machine as the table they are compared with:

| # | Target | Why this number |
|---|---|---|
| 1 | Output no more than 3 percent larger than `gzip -6` on each file | gzip keeps looking back across the whole stream; PPMO starts every 64 KiB block with nothing, which a file transfer needs. Being level with gzip in spite of that is the aim; 3 percent is the room for it |
| 2 | Data that does not compress grows by less than 0.1 percent | version 2 can keep a block as it is |
| 3 | Compressing is not slower than version 1 | looking for better matches costs time; the gain in size must not be paid for with speed |
| 4 | Decompressing is at least 1.5 times as fast as version 1 | the 32,768-entry table made for every block is the known cost |
| 5 | Every version 1 archive still decodes, byte for byte | `testdata/golden/` |

Not a target: to match zstd. It uses a different kind of coding and a far
longer memory, and nothing planned for B13 brings PPMO level with it.

Each step of B13 adds a table below, made the same way on the same machine.

## What each idea is worth: a count before building

Before version 2 was written, a throw-away program counted the bytes each
planned idea would take on the files, block by block, with the code lengths
the real table builder picks. It wrote no format and is not in the
repository; the numbers are an estimate of the blocks alone, without the
archive's header.

| File | Version 1 | gzip -6 | Distances coded | and lazy matching | and no split at the pivot | and depth 64 |
|---|---:|---:|---:|---:|---:|---:|
| `dickens.txt` | 349,087 | 292,348 | 318,852 | 312,157 | 305,197 | 304,414 |
| `source.tar` | 1,753,607 | 1,368,295 | 1,527,550 | 1,502,305 | 1,459,333 | 1,450,351 |
| `docs.tar` | 3,898,608 | 3,714,379 | 3,804,518 | 3,796,991 | 3,783,346 | 3,782,631 |
| `source.tar.gz` | 1,363,550 | 1,346,985 | 1,350,546 | 1,350,546 | 1,350,389 | 1,350,389 |

"Distances coded" is the lengths and distances in slots with extra bits, as
DEFLATE has them, each with a Huffman table of its own, and a table header of
two presence bitmaps and four bits for each symbol in use.

What the count says:

- **Coding the distances is the large one**: 9 to 13 percent off the two text
  files.
- **Lazy matching**: about 2 percent more.
- **The split at the pivot costs size.** Without it the same blocks are 2.2
  percent smaller (`dickens.txt`) and 2.9 percent smaller (`source.tar`). The
  two halves of a block cannot copy from each other, and nothing was found
  that the split gives back for that. Finding the pivot also takes about a
  thousand small searches for every block.
- **All of it together leaves PPMO 4 to 7 percent larger than gzip** on the
  text files, and 2 percent on the documents. Target 1 above (within 3
  percent) is not reached by these ideas alone. What gzip still has: matches
  of three bytes (PPMO's shortest is four), and a memory that runs on across
  the whole file where PPMO starts each 64 KiB block with nothing.
