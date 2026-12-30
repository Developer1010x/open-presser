# Fuzzing

The decoder is meant to take bytes from somebody else. `decompress`,
`verify`, `inspect` and `block::decompress_block` must answer any input with
`Ok` or `Err`: no panic, no endless loop, no memory taken on the word of the
input. The tests in `crates/openpresser/tests/hostile.rs` check inputs a
person thought of. Fuzzing checks inputs nobody thought of.

This file says what is fuzzed, how to run it, and what the runs so far found.

## What is fuzzed

The fuzz project is `crates/openpresser/fuzz` (cargo-fuzz, libFuzzer). It is a
workspace of its own, so the stable build at the repository root never
compiles it. The library is built there without its `parallel` feature.

| Target | Input | What must hold |
|---|---|---|
| `decompress` | any bytes, as a whole archive | `decompress_with_limits`, `verify_with_limits` and `inspect` all answer; the first two agree; what decodes is as long as its header says; `ArchiveReader`, given the same bytes as a stream, gives the same bytes or refuses too |
| `decompress_block` | three bytes of expected length, then a block | the bytes are tried as a packed block of version 1 and as one of version 2. An `Ok` is exactly the expected length. No checksum stands in front of a block, so every byte reaches the decoder. A `Decoder` kept for the whole run answers as a fresh one does, for both |
| `deserialise_table` | a code table of version 1, then bits | a table that is accepted can be used to read tokens, and never more of them than asked for |
| `roundtrip` | two bytes choosing block size and depth, then data | what `compress` and `compress_v1` make is accepted and comes back byte for byte; `ArchiveWriter` makes the same archive; `Encoder` makes the same blocks, used once or many times |
| `structured` | one byte choosing a valid archive (seven of version 2, the same seven of version 1), then "set this byte to that value" changes | as `decompress`. The header checksum is recomputed after the changes, so they reach the code behind that check, which random bytes almost never do |

What each target does is written once, in `fuzz/checks.rs`. The targets in
`fuzz/fuzz_targets/` only hand their input to it.

## Saved inputs are tests

`crates/openpresser/tests/fuzz_inputs.rs` is an ordinary test. It runs every
file under `fuzz/seeds/<target>/` and `fuzz/regressions/<target>/` through
`fuzz/checks.rs` with the stable compiler, on every platform CI has.

- `fuzz/seeds/` holds the inputs a run starts from: small archives the command
  line tool made, and blocks and tables cut from them.
- `fuzz/regressions/` is for inputs that once made a target fail. There are
  none so far.

**When the fuzzer finds something:** it writes the input to
`fuzz/artifacts/<target>/`. Fix the cause, then copy that file to
`fuzz/regressions/<target>/`. From then on `cargo test` checks it for good.

## How to run it

It needs a nightly compiler (for the sanitizer) and cargo-fuzz:

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --version 0.13.2 --locked
```

From `crates/openpresser`:

```sh
mkdir -p fuzz/corpus/structured
cargo +nightly fuzz run structured fuzz/corpus/structured fuzz/seeds/structured -- \
  -max_total_time=3600 -rss_limit_mb=1024 -timeout=10 -max_len=65536 -print_final_stats=1
```

- `-rss_limit_mb=1024`: memory above 1 GiB is a finding. This is what makes
  "memory grows" fail a run.
- `-timeout=10`: one input that takes more than 10 seconds is a finding. This
  is what makes "loops" fail a run.
- `-max_len=65536` is the longest input the fuzzer makes. **For `roundtrip`
  use `-max_len=200000`**: its input is the data to compress, and with the
  default block size of 64 KiB a shorter limit never makes a full block or a
  second one.
- `fuzz/corpus/<target>` is where the fuzzer keeps the inputs it finds
  interesting. It is not in git, and the fuzzer stops with an error if the
  folder is not there, hence the `mkdir`.

`-max_total_time` counts time on the clock. If the machine sleeps during a
run, the run is shorter than it says, and libFuzzer reports the time asleep as
one "slow" input. Check `stat::slowest_unit_time_sec` in the output; it should
be 0 or close to it.

## In CI

| Where | When | How long |
|---|---|---|
| `fuzz` job in `.github/workflows/ci.yml` | every pull request | 60 seconds for each target |
| `.github/workflows/fuzz.yml` | every night, and by hand | 10 minutes for each target by default |

Both start from the seeds in the repository and use the limits above. A
failing input is kept as a file to download from the run.

Both use one nightly compiler by date, `nightly-2026-12-27`, the one the
recorded runs below used. "The newest nightly" would let a broken nightly fail
the fuzz jobs of a pull request that changed nothing. Move the date on
purpose, in both workflow files and here.

## Runs

### 30 December 2026: one hour for each target on format version 2, no finding

B13 added format version 2: a block is kept as it is or packed, a packed
block has two code tables and coded distances, and it is decoded in one
pass. The reader of version 1 stays. The record below is for that code. The
targets were extended for it: `decompress_block` tries every input as a
packed block of each version; `roundtrip` writes and reads an archive of
each version, and codes a block in both forms; `structured` starts from
fourteen archives, seven of each version. Seeds in the form of version 2
were added for `decompress` and `decompress_block`.

| | |
|---|---|
| Code | the branch `feat/bhavana-b13-codec-v2` at the commit "review: what three readings of the codec v2 branch found" (`77f7a40`). After it the branch changed one bound in a test, documents, and one comment line in the library |
| Compiler | rustc 1.103.0-nightly (087137af9 2026-12-26) |
| Tool | cargo-fuzz 0.13.2 |
| Machine | Linux 7.0.0-48-generic, x86_64, 8 cores, one run at a time |
| Command | as under "How to run it", with `-max_total_time=3600`, and `-max_len=200000` for `roundtrip` |

| Target | Executions | Seconds | Peak memory | Slowest input | Findings |
|---|---|---|---|---|---|
| `structured` | 3,952,810 | 3,601 | 208 MB | under 1 s | 0 |
| `decompress` | 11,264,952 | 3,601 | 249 MB | under 1 s | 0 |
| `decompress_block` | 16,161,200 | 3,601 | 241 MB | under 1 s | 0 |
| `deserialise_table` | 52,618,351 | 3,601 | 219 MB | under 1 s | 0 |
| `roundtrip` | 11,717 | 3,601 | 300 MB | under 1 s | 0 |

84,009,030 executions in all. No crash, no timeout, no run over the memory
limit, and no difference between a kept decoder and a fresh one, or between
the stream reader and `decompress`. The machine did not sleep during any of
them.

`roundtrip` made far fewer executions than the others, and fewer than in the
run of 29 December (about 3 a second against 11): each input is now
compressed and read back in both versions, and the inputs it had kept from
earlier runs are large. Of the inputs it keeps, 69 hold at least one full
block of the default size. `deserialise_table` reads a code table of version
1 only; the tables of version 2 are reached through `decompress_block` and
the three targets that read archives.

A first batch on this branch was stopped after 8 minutes, when a review asked
for changes to the library; it had found nothing. The record above is of the
batch started after those were made.

### 29 December 2026: one hour for each target on the rebuilt codec, no finding

B12 rebuilt the inside of the encoder and the decoder so that they keep their
working memory from block to block, and added the stream reader and writer.
The record below is for that code. The targets had by then been extended:
every archive also goes through `ArchiveReader`, which must agree with
`decompress`; one `Decoder` is kept for a whole run and must answer as a
fresh one does; `roundtrip` also checks `ArchiveWriter`, `pack_block` and
`compress_block` against the calls that take a whole input.

| | |
|---|---|
| Code | the branch `feat/bhavana-b12-streaming` at the commit "a failed command destroys nothing, and streams that fail or stay open" (`3e8ea27`). The library and the fuzz project were not changed after it on that branch |
| Compiler | rustc 1.103.0-nightly (087137af9 2026-12-26) |
| Tool | cargo-fuzz 0.13.2 |
| Machine | Linux 7.0.0-48-generic, x86_64, 8 cores, one run at a time |
| Command | as under "How to run it", with `-max_total_time=3600`, and `-max_len=200000` for `roundtrip` |

| Target | Executions | Seconds | Peak memory | Slowest input | Findings |
|---|---|---|---|---|---|
| `structured` | 1,001,082 | 3,601 | 373 MB | under 1 s | 0 |
| `decompress` | 5,111,403 | 3,601 | 387 MB | under 1 s | 0 |
| `decompress_block` | 16,334,928 | 3,601 | 384 MB | under 1 s | 0 |
| `deserialise_table` | 34,972,913 | 3,601 | 376 MB | under 1 s | 0 |
| `roundtrip` | 40,504 | 3,601 | 290 MB | under 1 s | 0 |

57,460,830 executions in all. No crash, no timeout, no run over the memory
limit, and no difference between a kept decoder and a fresh one, or between
the stream reader and `decompress`. The machine did not sleep during any of
them. Of the inputs `roundtrip` kept, 25 hold at least one full block of the
default size.

A first batch on this branch was stopped after 11 minutes, when a review
found faults in the stream code; it had found nothing. The record above is of
the batch started after those were fixed.

After these runs `master` was joined into the branch. It brought one change to
the decoder: the list of tokens now grows with `try_reserve`. The five targets
were run again for one minute each on the joined code, on 30 December 2026,
with no finding. The hour for each target has not been repeated on it.

### 28 to 29 December 2026: one hour for each target on the codec before B12, no finding

| | |
|---|---|
| Code | the branch `feat/bhavana-b11-fuzzing`, whose library source is equal to `master` at `bd2d724`. Commit `743d665` for the first four targets, `385966c` for `roundtrip` |
| Compiler | rustc 1.103.0-nightly (087137af9 2026-12-26) |
| Tool | cargo-fuzz 0.13.2 |
| Machine | Linux 7.0.0-48-generic, x86_64, 8 cores, one run at a time |
| Command | as under "How to run it", with `-max_total_time=3600`, and `-max_len=200000` for `roundtrip` |

| Target | Executions | Seconds | Peak memory | Slowest input | Findings |
|---|---|---|---|---|---|
| `structured` | 575,713 | 3,601 | 367 MB | under 1 s | 0 |
| `decompress` | 5,393,945 | 3,601 | 374 MB | under 1 s | 0 |
| `decompress_block` | 16,957,005 | 3,601 | 381 MB | under 1 s | 0 |
| `deserialise_table` | 14,372,377 | 3,601 | 371 MB | under 1 s | 0 |
| `roundtrip` | 15,498 | 3,602 | 444 MB | under 1 s | 0 |

37,314,538 executions in all. No crash, no timeout, no run over the memory
limit. The machine did not sleep during any of them.

`roundtrip` was run twice. The first hour (30,874 executions, no finding)
used `-max_len=65536`, and a review pointed out that it could then never make
a full block of the default 64 KiB size. The hour in the table used
`-max_len=200000` and a seed of three default-size blocks. Of the inputs the
fuzzer kept from it, 17 hold at least one full default-size block and 4 hold
two.

The memory figures are those of the whole fuzzing process, sanitizer
included, not of the decoder alone.

### 28 December 2026: an earlier batch, on the code before `bd2d724`

The same five runs were made the same day on the library as it was when B10
was merged (`4fc2725`), before the tidy-up in `bd2d724`. They are not the
record for the current code, and are noted here so that nothing is left out.

| Target | Executions | Findings | Note |
|---|---|---|---|
| `structured` | 499,724 | 0 | full hour |
| `decompress` | 5,231,912 | 0 | full hour |
| `decompress_block` | 12,156,118 | 0 | full hour |
| `roundtrip` | 30,050 | 0 | full hour |
| `deserialise_table` | 3,119,728 | 0 | **not a full hour, not counted** |

The laptop was put to sleep for 7,983 seconds during the `deserialise_table`
run. libFuzzer wrote one `slow-unit` file with that time. The same input runs
in 5 milliseconds, so it was the sleep and not the decoder. That run did about
16 minutes of real work.

## What this does not show

- That no failing input exists. Fuzzing finds bugs; it does not prove there
  are none. An hour for each target is the bar this project set, not an end.
- Anything about 32-bit machines, or any platform but 64-bit Linux: the runs
  were made there only.
- Anything about speed. `roundtrip` was slow in the runs of the version 1
  code (about 9 executions a second), because every block cost a
  32,768-entry table on each side; it tried far fewer inputs than the
  others.
