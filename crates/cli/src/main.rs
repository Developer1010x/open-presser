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
use openpresser::{
    compress, decompress_with_limits, inspect, verify_with_limits, ArchiveInfo, CompressOptions,
    DecodeLimits,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use weissman::{compute_score, display_score};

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
        /// Disable parallel block compression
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
        } => cmd_compress(&input, &output, block_kb, depth, !no_parallel),
        Commands::Decompress { input, output } => cmd_decompress(&input, &output),
        Commands::Bench { input, iters } => cmd_bench(&input, iters),
        Commands::Score { input } => cmd_score(&input),
        Commands::Measure { iters, files } => cmd_measure(iters, &files),
        Commands::Info { input } => cmd_info(&input),
        Commands::Verify { input } => cmd_verify(&input),
    }
}

/// Read `path` into memory, with a human error if the read fails.
fn read_input(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("reading {}", path.display()))
}

// ── Compress ─────────────────────────────────────────────────────────────

fn cmd_compress(
    input: &Path,
    output: &Path,
    block_kb: usize,
    depth: usize,
    parallel: bool,
) -> Result<()> {
    let data = read_input(input)?;

    let pb = progress_bar(data.len() as u64, "Compressing");

    let opts = CompressOptions {
        // A size that does not fit is given as it is; `compress` refuses it.
        block_size: block_kb.saturating_mul(1024),
        max_depth: depth,
        parallel,
    };

    let start = Instant::now();
    let compressed = compress(&data, &opts).context("compression failed")?;
    let elapsed = start.elapsed();

    pb.finish_and_clear();

    std::fs::write(output, &compressed).with_context(|| format!("writing {}", output.display()))?;

    let ratio = data.len() as f64 / compressed.len() as f64;
    let speed = (data.len() as f64 / 1_048_576.0) / elapsed.as_secs_f64();

    println!(
        "Compressed {} → {} bytes  ({:.4}×)  in {:.2?}  [{:.2} MB/s]",
        data.len(),
        compressed.len(),
        ratio,
        elapsed,
        speed
    );

    Ok(())
}

// ── Decompress ───────────────────────────────────────────────────────────

fn cmd_decompress(input: &Path, output: &Path) -> Result<()> {
    let data = read_input(input)?;

    let pb = progress_bar(data.len() as u64, "Decompressing");

    let start = Instant::now();
    let original = decompress_with_limits(&data, &LIMITS).context("decompression failed")?;
    let elapsed = start.elapsed();

    pb.finish_and_clear();

    std::fs::write(output, &original).with_context(|| format!("writing {}", output.display()))?;

    println!(
        "Decompressed {} → {} bytes  in {:.2?}",
        data.len(),
        original.len(),
        elapsed
    );

    Ok(())
}

// ── Bench ────────────────────────────────────────────────────────────────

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
    let data = read_input(input)?;

    let info = inspect(&data).context("not a valid PPMO archive")?;

    print_info(&input.display().to_string(), &info);
    Ok(())
}

// ── Verify ───────────────────────────────────────────────────────────────

fn cmd_verify(input: &Path) -> Result<()> {
    let data = read_input(input)?;

    let info = verify_with_limits(&data, &LIMITS).context("integrity check failed")?;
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
