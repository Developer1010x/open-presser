//! openpresser — OpenPresser compression CLI
//!
//! Commands:
//!   openpresser compress   <input> <output> [--block-kb 64] [--depth 32] [--no-parallel]
//!   openpresser decompress <input> <output>
//!   openpresser bench      <input> [--iters 3]
//!   openpresser score      <input>
//!   openpresser info       <input>
//!   openpresser verify     <input>

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use indicatif::{ProgressBar, ProgressStyle};
use openpresser::{
    compress_stream, decompress_stream, ArchiveInfo, ArchiveReader, CompressOptions, DecodeLimits,
};
use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::time::Instant;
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
        Commands::Info { input } => cmd_info(&input),
        Commands::Verify { input } => cmd_verify(&input),
    }
}

/// Read `path` into memory, with a human error if the read fails.
fn read_input(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("reading {}", path.display()))
}

// ── Compress ─────────────────────────────────────────────────────────────

fn cmd_compress(input: &Path, output: &Path, block_kb: usize, depth: usize) -> Result<()> {
    let source = File::open(input).with_context(|| format!("reading {}", input.display()))?;
    let length = source
        .metadata()
        .with_context(|| format!("reading {}", input.display()))?
        .len();

    let pb = progress_bar(length, "Compressing");

    let opts = CompressOptions {
        // A size that does not fit is given as it is; the library refuses it.
        block_size: block_kb.saturating_mul(1024),
        max_depth: depth,
        parallel: false,
    };

    let start = Instant::now();
    // One block of the file is in memory at a time, whatever its length.
    let result = File::create(output)
        .with_context(|| format!("writing {}", output.display()))
        .and_then(|target| {
            compress_stream(
                pb.wrap_read(BufReader::new(source)),
                length,
                BufWriter::new(target),
                &opts,
            )
            .context("compression failed")
        });
    let elapsed = start.elapsed();
    pb.finish_and_clear();
    let compressed = remove_on_failure(result, output)?;

    let ratio = length as f64 / compressed as f64;
    let speed = (length as f64 / 1_048_576.0) / elapsed.as_secs_f64();

    println!(
        "Compressed {} → {} bytes  ({:.4}×)  in {:.2?}  [{:.2} MB/s]",
        length, compressed, ratio, elapsed, speed
    );

    Ok(())
}

fn cmd_decompress(input: &Path, output: &Path) -> Result<()> {
    let source = File::open(input).with_context(|| format!("reading {}", input.display()))?;
    let length = source
        .metadata()
        .with_context(|| format!("reading {}", input.display()))?
        .len();

    let pb = progress_bar(length, "Decompressing");

    let start = Instant::now();
    let result = File::create(output)
        .with_context(|| format!("writing {}", output.display()))
        .and_then(|target| {
            decompress_stream(
                pb.wrap_read(BufReader::new(source)),
                BufWriter::new(target),
                &LIMITS,
            )
            .context("decompression failed")
        });
    let elapsed = start.elapsed();
    pb.finish_and_clear();
    // A block is written out as soon as it is checked, so a bad block later
    // in the archive leaves the ones before it in the file.
    let info = remove_on_failure(result, output)?;

    println!(
        "Decompressed {} → {} bytes  in {:.2?}",
        length, info.original_size, elapsed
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

// ── Info ─────────────────────────────────────────────────────────────────

fn cmd_info(input: &Path) -> Result<()> {
    let source = File::open(input).with_context(|| format!("reading {}", input.display()))?;
    let length = source
        .metadata()
        .with_context(|| format!("reading {}", input.display()))?
        .len();

    // The header and the directory are read, and no block.
    let reader = ArchiveReader::with_limits(BufReader::new(source), &LIMITS)
        .context("not a valid PPMO archive")?;
    let info = reader.info();
    // The directory says how long the archive is; the file must be that long.
    if info.compressed_size != length {
        anyhow::bail!(
            "not a valid PPMO archive: its directory describes {} bytes, and the file has {}",
            info.compressed_size,
            length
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

/// A command that failed after its output file was made leaves no half
/// written file behind.
fn remove_on_failure<T>(result: Result<T>, output: &Path) -> Result<T> {
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result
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
