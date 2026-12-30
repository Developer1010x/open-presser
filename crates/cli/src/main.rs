//! openpresser — OpenPresser compression CLI
//!
//! Commands:
//!   openpresser compress   <input> <output> [--block-kb 64] [--depth 32] [--no-parallel]
//!   openpresser decompress <input> <output>
//!   openpresser bench      <input> [--iters 3]
//!   openpresser score      <input>
//!   openpresser measure    [--iters 3] [FILE…]
//!   openpresser info       <input>
//!   openpresser verify     <input>

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use indicatif::{ProgressBar, ProgressStyle};
use openpresser::format::{DIR_ENTRY_LEN, HEADER_BASE_LEN};
use openpresser::{
    compress, compress_stream, decompress_stream, decompress_with_limits, ArchiveInfo,
    ArchiveReader, CompressOptions, DecodeLimits, EngineError,
};
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use weissman::{
    compute_score, display_score, gzip_compress, gzip_decompress, zstd_compress, zstd_decompress,
};

/// The files this tool opens are the user's own, of any size the user chose
/// to make. The library's default limits are for input from somebody else.
const LIMITS: DecodeLimits = DecodeLimits::UNLIMITED;

// ── CLI definition ────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(
    name = "openpresser",
    about = "OpenPresser PPMO compression engine",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Compress a file using PPMO
    Compress {
        /// Input file path
        input: PathBuf,
        /// Output file path
        output: PathBuf,
        /// Block size in KB
        #[arg(long = "block-kb", default_value_t = 64)]
        block_kb: usize,
        /// Hash chain search depth
        #[arg(long = "depth", default_value_t = 32)]
        depth: usize,
        /// Kept for old scripts; it changes nothing now. A file is
        /// compressed one block at a time, on one thread, so that it is
        /// never held in memory whole
        #[arg(long = "no-parallel")]
        no_parallel: bool,
    },

    /// Decompress a PPMO file
    Decompress {
        /// Input PPMO file
        input: PathBuf,
        /// Output file path
        output: PathBuf,
    },

    /// Benchmark compression speed and ratio
    Bench {
        /// Input file to benchmark
        input: PathBuf,
        /// Number of iterations to average
        #[arg(long = "iters", default_value_t = 3)]
        iters: usize,
    },

    /// Compute and display Weissman score
    Score {
        /// Input file to score
        input: PathBuf,
    },

    /// Measure ratio and throughput across a fixed set of corpora (markdown)
    Measure {
        /// Number of iterations per measurement (averaged)
        #[arg(long = "iters", default_value_t = 3)]
        iters: usize,
        /// Measure gzip (level 6) and zstd (level 3) on the same corpora
        /// too, and PPMO on one thread, each in a row of its own
        #[arg(long = "compare")]
        compare: bool,
        /// Extra files to measure alongside the built-in synthetic corpora
        #[arg(value_name = "FILE")]
        files: Vec<PathBuf>,
    },

    /// Show metadata about a PPMO archive (no full decompression)
    Info {
        /// Input PPMO file
        input: PathBuf,
    },

    /// Verify the integrity of a PPMO archive (checks every block CRC32)
    Verify {
        /// Input PPMO file
        input: PathBuf,
    },
}

// ── Main ─────────────────────────────────────────────────────────────────

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Compress {
            input,
            output,
            block_kb,
            depth,
            no_parallel,
        } => {
            let _ = no_parallel;
            cmd_compress(&input, &output, block_kb, depth)
        }
        Commands::Decompress { input, output } => cmd_decompress(&input, &output),
        Commands::Bench { input, iters } => cmd_bench(&input, iters),
        Commands::Score { input } => cmd_score(&input),
        Commands::Measure {
            iters,
            compare,
            files,
        } => {
            if compare {
                cmd_compare(iters, &files)
            } else {
                cmd_measure(iters, &files)
            }
        }
        Commands::Info { input } => cmd_info(&input),
        Commands::Verify { input } => cmd_verify(&input),
    }
}

/// Read `path` into memory, with a human error if the read fails.
fn read_input(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("reading {}", path.display()))
}

// ── Compress ─────────────────────────────────────────────────────────────

/// Whether `a` and `b` are one ordinary file, by whatever names: the same
/// path, a link to it, or a second name of it (a hard link).
fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(about_a), Ok(about_b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    if !about_a.is_file() || !about_b.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        about_a.dev() == about_b.dev() && about_a.ino() == about_b.ino()
    }
    // Elsewhere a second name of a file is not seen, only the same path
    // and links to it.
    #[cfg(not(unix))]
    {
        matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
    }
}

/// Refuses to write a result over the file it is made from.
///
/// The result is copied into the output at the end, and a copy can be cut
/// short: the machine loses power, the command is killed. With another
/// file as the output the input is still whole then. With the input itself
/// as the output, nothing whole would be left under any name the user gave.
fn refuse_same_file(input: &Path, output: &Path) -> Result<()> {
    if same_file(input, output) {
        anyhow::bail!(
            "{} and {} are the same file. Give the output another name; nothing was changed",
            input.display(),
            output.display()
        );
    }
    Ok(())
}

fn cmd_compress(input: &Path, output: &Path, block_kb: usize, depth: usize) -> Result<()> {
    refuse_same_file(input, output)?;
    let opts = CompressOptions {
        // A size that does not fit is given as it is; the library refuses it.
        block_size: block_kb.saturating_mul(1024),
        max_depth: depth,
        parallel: false,
    };
    // Options the library refuses are refused before anything is read.
    compress(&[], &opts).context("compression failed")?;

    let reading = || format!("reading {}", input.display());
    // An archive holds the length of its input in its header, so it must be
    // known before the first byte is compressed. An ordinary file says how
    // long it is, and is believed unless it says it is empty: some files
    // that say so are not (those under `/proc` are made as they are read),
    // and an empty one costs nothing to copy.
    //
    // The length is asked of the file that was opened, not of its name: a
    // name can be given to another file between the two.
    let mut copy_first = false;
    let start = Instant::now();

    let (mut made, length, compressed) = loop {
        let mut source = File::open(input).with_context(reading)?;
        let about = source.metadata().with_context(reading)?;
        let believe = !copy_first && about.is_file() && about.len() > 0;
        // What is not believed (a pipe, `/dev/stdin`, and the files above)
        // is copied to a file of our own first, which is how its length is
        // learnt.
        let mut spooled;
        let length = if believe {
            about.len()
        } else {
            spooled = Scratch::near(output)?;
            let length = std::io::copy(&mut source, spooled.file()).with_context(reading)?;
            spooled.rewind()?;
            source = spooled.take_file();
            length
        };

        let pb = progress_bar(length, "Compressing");
        // The archive is made in a file of our own, one block of the input
        // in memory at a time. Bytes added to the input after its length
        // was read are not part of it.
        let mut made = Scratch::near(output)?;
        let done = compress_stream(
            pb.wrap_read(BufReader::new(source).take(length)),
            length,
            BufWriter::new(made.file()),
            &opts,
        );
        pb.finish_and_clear();
        match done {
            Ok(compressed) => break (made, length, compressed),
            // A file that gave fewer bytes than it said it has: some do
            // (those under `/sys` say 4096 whatever they hold). It is read
            // again, this time copied first, for what is really in it.
            Err(EngineError::LengthMismatch) if believe => copy_first = true,
            Err(error) => return Err(error).context("compression failed"),
        }
    };
    // Only a finished archive reaches the output.
    made.copy_to(output)?;
    let elapsed = start.elapsed();

    let ratio = length as f64 / compressed as f64;
    let speed = (length as f64 / 1_048_576.0) / elapsed.as_secs_f64();

    println!(
        "Compressed {} → {} bytes  ({:.4}×)  in {:.2?}  [{:.2} MB/s]",
        length, compressed, ratio, elapsed, speed
    );

    Ok(())
}

fn cmd_decompress(input: &Path, output: &Path) -> Result<()> {
    refuse_same_file(input, output)?;
    let reading = || format!("reading {}", input.display());
    let source = File::open(input).with_context(reading)?;
    let length = source.metadata().with_context(reading)?.len();

    let pb = progress_bar(length, "Decompressing");
    let start = Instant::now();

    let info = if is_device_or_pipe(output) {
        // Nothing is there to keep safe, and what is written cannot be
        // taken back: the blocks go straight out as they are checked.
        let target = OpenOptions::new()
            .write(true)
            .open(output)
            .with_context(|| format!("writing {}", output.display()))?;
        decompress_stream(
            pb.wrap_read(BufReader::new(source)),
            BufWriter::new(target),
            &LIMITS,
        )
        .with_context(|| format!("decompression into {} failed", output.display()))?
    } else {
        // Decoded into a file of our own, every block checked on the way.
        // Only a whole, checked result reaches the output.
        let mut made = Scratch::near(output)?;
        let info = decompress_stream(
            pb.wrap_read(BufReader::new(source)),
            BufWriter::new(made.file()),
            &LIMITS,
        )
        .context("decompression failed")?;
        made.copy_to(output)?;
        info
    };
    let elapsed = start.elapsed();
    pb.finish_and_clear();

    println!(
        "Decompressed {} → {} bytes  in {:.2?}",
        info.compressed_size, info.original_size, elapsed
    );

    Ok(())
}

fn cmd_bench(input: &Path, iters: usize) -> Result<()> {
    let data = read_input(input)?;

    println!(
        "Benchmarking {} ({} bytes, {} iterations)…",
        input.display(),
        data.len(),
        iters
    );

    let ws = compute_score(&data, iters).context("benchmarking")?;
    display_score(&ws);

    Ok(())
}

// ── Score ────────────────────────────────────────────────────────────────

fn cmd_score(input: &Path) -> Result<()> {
    let data = read_input(input)?;

    println!("Scoring {} ({} bytes)…", input.display(), data.len());

    let ws = compute_score(&data, 1).context("scoring")?;
    display_score(&ws);

    Ok(())
}

// ── Measure ──────────────────────────────────────────────────────────────

/// Emit a reproducible markdown table of ratio and throughput across a fixed
/// set of synthetic corpora, plus any files passed in.
fn cmd_measure(iters: usize, files: &[PathBuf]) -> Result<()> {
    let iters = iters.max(1);
    let mut corpora: Vec<(String, Vec<u8>)> = vec![
        ("synthetic/text-64k".into(), synthetic_text(64 * 1024)),
        ("synthetic/text-256k".into(), synthetic_text(256 * 1024)),
        ("synthetic/random-64k".into(), synthetic_random(64 * 1024)),
        ("synthetic/zeros-64k".into(), vec![0u8; 64 * 1024]),
    ];
    for path in files {
        let data = read_input(path)?;
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        corpora.push((escape_label(name), data));
    }

    let opts = CompressOptions::default();

    println!("# PPMO measurement");
    println!();
    println!(
        "`openpresser measure --iters {iters}` on {} corpora. Each row is the \
         average of {iters} runs; numbers are machine-specific — compare \
         deltas between runs on the same host, not absolute values.",
        corpora.len()
    );
    println!();
    println!("| Corpus | Bytes | Packed | Ratio | Compress MB/s | Decompress MB/s |");
    println!("|---|---:|---:|---:|---:|---:|");

    for (label, data) in &corpora {
        let packed = compress(data, &opts).context("compression failed")?;
        // Untimed warm-up already done by the line above for compress; warm
        // decompress separately so neither side pays for cold caches. The
        // round-trip is also where measure notices a codec that returned
        // the wrong bytes — without this check the table would still print.
        let round_trip =
            decompress_with_limits(&packed, &LIMITS).context("decompression failed")?;
        anyhow::ensure!(
            round_trip == *data,
            "round-trip mismatch on corpus {label}: {} bytes in, {} out",
            data.len(),
            round_trip.len(),
        );

        let c_elapsed = time_average(iters, || {
            compress(data, &opts).expect("warm-up already succeeded");
        });
        let d_elapsed = time_average(iters, || {
            decompress_with_limits(&packed, &LIMITS).expect("warm-up already succeeded");
        });

        let ratio = if packed.is_empty() {
            1.0
        } else {
            data.len() as f64 / packed.len() as f64
        };
        let c_mbs = throughput_mbs(data.len(), c_elapsed);
        let d_mbs = throughput_mbs(data.len(), d_elapsed);
        println!(
            "| {label} | {} | {} | {ratio:.4}× | {c_mbs:.2} | {d_mbs:.2} |",
            data.len(),
            packed.len(),
        );
    }

    Ok(())
}

/// `measure --compare`: the same corpora and the same timing as `measure`,
/// with one row for each of four codecs, so that PPMO can be read against
/// the tools everybody has.
///
/// - `ppmo`: the library's `compress` as it is by default, which uses the
///   threads the machine has.
/// - `ppmo 1 thread`: the same with `parallel` off. The other two run on
///   one thread, so this is the row to compare with them; it is also what
///   a caller that codes one block at a time gets.
/// - `gzip -6` and `zstd -3`: both at their default level.
///
/// Two more corpora are built in here: a log and a file of JSON records,
/// about 1 MiB each, made the same way on every machine.
fn cmd_compare(iters: usize, files: &[PathBuf]) -> Result<()> {
    let iters = iters.max(1);
    let mut corpora: Vec<(String, Vec<u8>)> = vec![
        ("synthetic/text-64k".into(), synthetic_text(64 * 1024)),
        ("synthetic/random-64k".into(), synthetic_random(64 * 1024)),
        ("synthetic/zeros-64k".into(), vec![0u8; 64 * 1024]),
        ("synthetic/log-1m".into(), synthetic_log(1024 * 1024)),
        ("synthetic/json-1m".into(), synthetic_json(1024 * 1024)),
    ];
    for path in files {
        let data = read_input(path)?;
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
        corpora.push((escape_label(name), data));
    }

    type Pack = Box<dyn Fn(&[u8]) -> Result<Vec<u8>>>;
    let ppmo = |parallel: bool| -> Pack {
        Box::new(move |data| {
            let opts = CompressOptions {
                parallel,
                ..CompressOptions::default()
            };
            compress(data, &opts).context("compression failed")
        })
    };
    let unpack_ppmo = || -> Pack {
        Box::new(|p| decompress_with_limits(p, &LIMITS).context("decompression failed"))
    };
    let codecs: Vec<(&str, Pack, Pack)> = vec![
        ("ppmo", ppmo(true), unpack_ppmo()),
        ("ppmo 1 thread", ppmo(false), unpack_ppmo()),
        (
            "gzip -6",
            Box::new(gzip_compress),
            Box::new(gzip_decompress),
        ),
        (
            "zstd -3",
            Box::new(zstd_compress),
            Box::new(zstd_decompress),
        ),
    ];

    println!("# PPMO against gzip and zstd");
    println!();
    println!(
        "`openpresser measure --compare --iters {iters}` on {} corpora. Each row is the \
         average of {iters} runs; numbers are machine-specific — compare \
         rows of one run, not runs on different hosts.",
        corpora.len()
    );
    println!();
    println!("| Corpus | Codec | Bytes | Packed | Ratio | Compress MB/s | Decompress MB/s |");
    println!("|---|---|---:|---:|---:|---:|---:|");

    for (label, data) in &corpora {
        for (codec, pack, unpack) in &codecs {
            // One run of each that is not timed, and that is checked: a
            // codec that gives back other bytes has no place in the table.
            let packed = pack(data)?;
            let back = unpack(&packed)?;
            anyhow::ensure!(
                back == *data,
                "{codec} on {label}: the bytes came back changed"
            );

            let c_elapsed = time_average(iters, || {
                pack(data).expect("warm-up already succeeded");
            });
            let d_elapsed = time_average(iters, || {
                unpack(&packed).expect("warm-up already succeeded");
            });
            let ratio = if packed.is_empty() {
                1.0
            } else {
                data.len() as f64 / packed.len() as f64
            };
            println!(
                "| {label} | {codec} | {} | {} | {ratio:.4}× | {:.2} | {:.2} |",
                data.len(),
                packed.len(),
                throughput_mbs(data.len(), c_elapsed),
                throughput_mbs(data.len(), d_elapsed),
            );
        }
    }

    Ok(())
}

/// A stream of numbers that is the same on every machine (SplitMix64).
fn numbers(mut state: u64) -> impl FnMut() -> u64 {
    move || {
        state = state.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
}

/// About `size` bytes of lines as a server writes them: a time that goes
/// up, a level, a part of the program, and a message with numbers in it.
fn synthetic_log(size: usize) -> Vec<u8> {
    const LEVELS: [&str; 5] = ["INFO", "INFO", "INFO", "WARN", "DEBUG"];
    const PARTS: [&str; 6] = [
        "net::session",
        "net::files",
        "window",
        "pipeline::webrtc",
        "gate",
        "discovery",
    ];
    const MESSAGES: [&str; 8] = [
        "connection {} accepted from 192.168.1.{}",
        "frame {} decoded in {} us",
        "transfer {} wrote chunk {} to disk",
        "ability request {} answered with code {}",
        "ice candidate {} gathered on interface {}",
        "prompt {} dismissed after {} ms",
        "block {} acknowledged, window now {}",
        "peer {} sent keepalive, round trip {} ms",
    ];
    let mut next = numbers(1);
    let mut out = Vec::with_capacity(size + 128);
    let mut millis: u64 = 1_798_000_000_000;
    while out.len() < size {
        let r = next();
        millis += r % 900;
        let message = MESSAGES[(r >> 8) as usize % MESSAGES.len()]
            .replacen("{}", &((r >> 16) % 5000).to_string(), 1)
            .replacen("{}", &((r >> 32) % 250).to_string(), 1);
        out.extend_from_slice(
            format!(
                "2026-12-30T{:02}:{:02}:{:02}.{:03}Z {:5} {}: {}\n",
                (millis / 3_600_000) % 24,
                (millis / 60_000) % 60,
                (millis / 1000) % 60,
                millis % 1000,
                LEVELS[(r >> 4) as usize % LEVELS.len()],
                PARTS[(r >> 12) as usize % PARTS.len()],
                message
            )
            .as_bytes(),
        );
    }
    out.truncate(size);
    out
}

/// About `size` bytes of JSON: an array of records with the same keys and
/// values of several kinds.
fn synthetic_json(size: usize) -> Vec<u8> {
    const NAMES: [&str; 8] = [
        "asha", "bharat", "chitra", "dev", "esha", "farid", "gauri", "hari",
    ];
    const CITIES: [&str; 5] = ["Bengaluru", "Mysuru", "Hubballi", "Mangaluru", "Udupi"];
    let mut next = numbers(2);
    let mut out = Vec::with_capacity(size + 256);
    out.push(b'[');
    let mut id = 0u64;
    while out.len() < size {
        let r = next();
        id += 1 + r % 3;
        out.extend_from_slice(
            format!(
                "{{\"id\":{id},\"name\":\"{}\",\"city\":\"{}\",\"active\":{},\"score\":{}.{:02},\
\"tags\":[\"t{}\",\"t{}\"],\"token\":\"{:016x}\"}},\n",
                NAMES[(r >> 3) as usize % NAMES.len()],
                CITIES[(r >> 9) as usize % CITIES.len()],
                r & 1 == 0,
                (r >> 20) % 100,
                (r >> 28) % 100,
                (r >> 36) % 12,
                (r >> 40) % 12,
                next()
            )
            .as_bytes(),
        );
    }
    out.truncate(size);
    out
}

/// Make an arbitrary string safe to sit between two `|` in a markdown table
/// row: escape literal pipes and turn CR or LF into a space, so one column
/// stays one column even when the user's file is called `a|b` or has a
/// newline in its name.
fn escape_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '|' => out.push_str("\\|"),
            '\r' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Repeating English text. The passage is the same one the Criterion
/// benchmark uses so a measure run and a criterion run see the same input.
fn synthetic_text(size: usize) -> Vec<u8> {
    let text = b"The quick brown fox jumps over the lazy dog. \
                 OpenPresser middle-out compression is revolutionary! \
                 Silicon City Developers change the world. ";
    let mut v = Vec::with_capacity(size);
    while v.len() < size {
        v.extend_from_slice(text);
    }
    v.truncate(size);
    v
}

/// Deterministic SplitMix64 pseudo-random bytes. Eight bytes per call, with
/// the full avalanche mix — close enough to incompressible that PPMO reports
/// a ratio near 1.0, which is the honest baseline for a random stream.
fn synthetic_random(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size);
    let mut state: u64 = 0;
    while out.len() < size {
        state = state.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        let r = z ^ (z >> 31);
        out.extend_from_slice(&r.to_le_bytes());
    }
    out.truncate(size);
    out
}

fn time_average(iters: usize, mut f: impl FnMut()) -> Duration {
    let n = iters.max(1);
    let start = Instant::now();
    for _ in 0..n {
        f();
    }
    start.elapsed() / n as u32
}

fn throughput_mbs(bytes: usize, elapsed: Duration) -> f64 {
    if elapsed.is_zero() {
        return f64::INFINITY;
    }
    (bytes as f64 / 1_048_576.0) / elapsed.as_secs_f64()
}

// ── Info ─────────────────────────────────────────────────────────────────

fn cmd_info(input: &Path) -> Result<()> {
    let source = File::open(input).with_context(|| format!("reading {}", input.display()))?;
    let about = source
        .metadata()
        .with_context(|| format!("reading {}", input.display()))?;
    let (is_file, length) = (about.is_file(), about.len());

    // The header and the directory are read, and no block.
    let reader = ArchiveReader::with_limits(BufReader::new(source), &LIMITS)
        .context("not a valid PPMO archive")?;
    let info = reader.info();
    // The directory says how long the archive is; the input must be that
    // long. A file says how long it is. A pipe does not: what is left of it
    // is read and counted (and not kept), up to one byte more than there
    // should be, which is enough to know.
    let length = if is_file {
        length
    } else {
        let read_so_far =
            HEADER_BASE_LEN as u64 + u64::from(info.block_count) * DIR_ENTRY_LEN as u64;
        let should_be_left = info.compressed_size - read_so_far;
        let left = std::io::copy(
            &mut reader.into_inner().take(should_be_left.saturating_add(1)),
            &mut std::io::sink(),
        )
        .with_context(|| format!("reading {}", input.display()))?;
        read_so_far + left
    };
    if info.compressed_size != length {
        anyhow::bail!(
            "not a valid PPMO archive: its directory describes {} bytes, and {} {}",
            info.compressed_size,
            if is_file {
                "the file has"
            } else {
                "the input has"
            },
            if length > info.compressed_size {
                "more".to_string()
            } else {
                length.to_string()
            }
        );
    }

    print_info(&input.display().to_string(), &info);
    Ok(())
}

fn cmd_verify(input: &Path) -> Result<()> {
    let source = File::open(input).with_context(|| format!("reading {}", input.display()))?;

    // Every block is decoded and checked, and nothing is kept of it.
    let info = decompress_stream(BufReader::new(source), std::io::sink(), &LIMITS)
        .context("integrity check failed")?;
    print_info(&input.display().to_string(), &info);
    println!(
        "OK: archive is intact ({} block(s) verified)",
        info.block_count
    );
    Ok(())
}

fn print_info(path: &str, info: &ArchiveInfo) {
    println!("PPMO archive: {path}");
    println!("  format version : {}", info.version);
    println!(
        "  parallel       : {}",
        if info.parallel { "yes" } else { "no" }
    );
    println!("  blocks         : {}", info.block_count);
    println!("  block size     : {} bytes", info.block_size);
    println!("  original size  : {} bytes", info.original_size);
    println!("  compressed size: {} bytes", info.compressed_size);
    println!("  ratio          : {:.4}×", info.ratio);
    println!("  space saving   : {:.2}%", info.space_saving * 100.0);
}

// ── Helpers ───────────────────────────────────────────────────────────────

/// A file of this run's own, to do its work in. It is removed when the
/// run is done with it, whether the run succeeded or not.
///
/// `compress` and `decompress` never write their result into the output as
/// they go. They write it here, and copy it into the output when it is
/// whole. That keeps three things at once:
///
/// - memory stays small, whatever the length of the file;
/// - a run that fails, for any reason and at any point before the copy, has
///   not touched the output;
/// - the output is written into, not replaced, so its permissions, owner
///   and links are what they were.
///
/// The input and the output may not be the same file: see
/// `refuse_same_file`.
///
/// The price is room on the disk for the result a second time while the
/// run lasts, and the time to copy it.
struct Scratch {
    path: PathBuf,
    file: Option<File>,
    /// Set when this file is the only whole copy of a result: it is then
    /// left where it is, and the user is told where.
    keep: bool,
}

/// Whether something is at `path` that is not an ordinary file.
fn is_device_or_pipe(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|about| !about.is_file())
}

impl Scratch {
    /// A new, empty file in the folder of `output`, where there is room for
    /// the result if there is room anywhere; or, if no file can be made
    /// there, in the system's folder for temporary files. For an `output`
    /// that is a device or a pipe, whose folder is no place for files, in
    /// that folder at once.
    fn near(output: &Path) -> Result<Self> {
        // Beside the file the output really is: a link (`/dev/stdout` sent
        // to a file is one) is followed first, or the folder would be the
        // link's, which may be a small one held in memory.
        let real = std::fs::canonicalize(output).unwrap_or_else(|_| output.to_path_buf());
        let beside = match real.parent() {
            Some(folder) if !folder.as_os_str().is_empty() => folder.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let folders = if is_device_or_pipe(output) {
            vec![std::env::temp_dir()]
        } else {
            vec![beside, std::env::temp_dir()]
        };
        let mut last = None;
        for folder in folders {
            // A name that is free: `create_new` makes the file only if no
            // file of that name is there, so nothing of anybody's is ever
            // opened or written over.
            for attempt in 0..1000u32 {
                let path =
                    folder.join(format!(".openpresser-{}-{attempt}.tmp", std::process::id()));
                let mut options = OpenOptions::new();
                options.read(true).write(true).create_new(true);
                // It holds the user's data: for the user alone.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                match options.open(&path) {
                    Ok(file) => {
                        return Ok(Self {
                            path,
                            file: Some(file),
                            keep: false,
                        })
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        last = Some((path, error));
                        break;
                    }
                }
            }
        }
        match last {
            Some((path, error)) => {
                Err(error).with_context(|| format!("making a file to work in, {}", path.display()))
            }
            None => anyhow::bail!("no free name for a file to work in"),
        }
    }

    fn file(&mut self) -> &mut File {
        self.file
            .as_mut()
            .expect("the file is there until it is taken")
    }

    fn rewind(&mut self) -> Result<()> {
        self.file()
            .seek(SeekFrom::Start(0))
            .with_context(|| format!("reading {}", self.path.display()))?;
        Ok(())
    }

    /// The file itself, to read from. It is still removed when `self` is
    /// dropped; what was taken stays readable until it is closed.
    fn take_file(&mut self) -> File {
        self.file.take().expect("taken once")
    }

    /// Writes all that is in this file into `output`. This is the first
    /// moment `output` is opened.
    ///
    /// Opening it empties it. If the copy then fails (the disk is full: the
    /// result needs its room twice until this is done), this file is the
    /// only whole copy of the result. It is then kept, and the error says
    /// where it is. The input is whole whatever happens: it is never the
    /// same file as `output` (`refuse_same_file`).
    fn copy_to(&mut self, output: &Path) -> Result<()> {
        self.file()
            .flush()
            .with_context(|| format!("writing {}", self.path.display()))?;
        self.rewind()?;
        let mut target =
            File::create(output).with_context(|| format!("writing {}", output.display()))?;
        let ordinary = !is_device_or_pipe(output);
        let copied = std::io::copy(self.file(), &mut target).and_then(|_| {
            // Until the system says the bytes are on the disk, this file is
            // still the only copy that is sure. An error that comes late (a
            // disk over the network, a quota) comes here. A device or a
            // pipe has no disk to ask.
            if ordinary {
                target.sync_all()
            } else {
                target.flush()
            }
        });
        self.after_copy(output, ordinary, copied)
    }

    /// What follows from how the copy into `output` went: if it failed and
    /// `output` is an ordinary file, this file is kept and the error says
    /// where it is.
    fn after_copy(
        &mut self,
        output: &Path,
        ordinary: bool,
        copied: std::io::Result<()>,
    ) -> Result<()> {
        let copied = copied.with_context(|| format!("writing {}", output.display()));
        // A device or a pipe had nothing in it to lose, and the input is
        // still there: nothing to keep for.
        if copied.is_err() && ordinary {
            self.keep = true;
            return copied.with_context(|| {
                format!(
                    "{} is not complete. The whole result is kept in {}",
                    output.display(),
                    self.path.display()
                )
            });
        }
        copied
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Closed first: a file that is open cannot be removed everywhere.
        self.file.take();
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn progress_bar(len: u64, msg: &'static str) -> ProgressBar {
    let pb = ProgressBar::new(len);
    pb.set_style(
        ProgressStyle::with_template(
            "{msg} [{elapsed_precise}] [{bar:40.cyan/blue}] {bytes}/{total_bytes} ({eta})",
        )
        .expect("progress template is a fixed string")
        .progress_chars("=>-"),
    );
    pb.set_message(msg);
    pb
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of this test's own, empty, among the temporary files.
    fn folder(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("openpresser-unit-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn failed() -> std::io::Result<()> {
        Err(std::io::Error::other("no room"))
    }

    /// The copy into an ordinary file failed part of the way: the file to
    /// work in is the only whole copy of the result. It is still there
    /// after the run, with everything in it, and the error names it.
    #[test]
    fn a_result_that_could_not_be_copied_out_is_kept() {
        let folder = folder("kept");
        let output = folder.join("out.bin");
        std::fs::write(&output, b"half a res").unwrap();

        let mut made = Scratch::near(&output).unwrap();
        made.file().write_all(b"the whole result").unwrap();
        let kept_at = made.path.clone();
        let error = made.after_copy(&output, true, failed()).unwrap_err();
        let said = format!("{error:#}");
        assert!(said.contains(&kept_at.display().to_string()), "{said}");
        assert!(said.contains("is not complete"), "{said}");
        drop(made);
        assert_eq!(std::fs::read(&kept_at).unwrap(), b"the whole result");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// A copy that worked, and a failed copy into a device or a pipe (which
    /// had nothing in it to lose): the file to work in is removed.
    #[test]
    fn a_file_to_work_in_is_removed_when_it_is_not_the_only_copy() {
        let folder = folder("removed");
        let output = folder.join("out.bin");

        let mut made = Scratch::near(&output).unwrap();
        let path = made.path.clone();
        made.after_copy(&output, true, Ok(())).unwrap();
        drop(made);
        assert!(!path.exists());

        let mut made = Scratch::near(&output).unwrap();
        let path = made.path.clone();
        assert!(made.after_copy(&output, false, failed()).is_err());
        drop(made);
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
