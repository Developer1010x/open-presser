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
use std::io::{BufReader, BufWriter, Cursor, Read, Write};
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
    let opts = CompressOptions {
        // A size that does not fit is given as it is; the library refuses it.
        block_size: block_kb.saturating_mul(1024),
        max_depth: depth,
        parallel: false,
    };
    // Asked before the output is opened, which empties it: options the
    // library refuses must not cost the file that is there.
    openpresser::compress(&[], &opts).context("compression failed")?;

    let source = Source::open(input, output)?;
    let length = source.len();
    let pb = progress_bar(length, "Compressing");
    let start = Instant::now();

    let writing = || format!("writing {}", output.display());
    let compressed = if is_ordinary_or_new(output) {
        // One block of the file is in memory at a time, whatever its length.
        let target = File::create(output).with_context(writing)?;
        compress_stream(
            pb.wrap_read(source.reader()?),
            length,
            BufWriter::new(target),
            &opts,
        )
        .context("compression failed")?
    } else {
        // A pipe or a device cannot go back to fill in the directory, which
        // stands in front of the blocks: the archive is made in memory and
        // written out whole.
        let mut archive = Cursor::new(Vec::new());
        let compressed =
            compress_stream(pb.wrap_read(source.reader()?), length, &mut archive, &opts)
                .context("compression failed")?;
        let mut target = File::create(output).with_context(writing)?;
        target.write_all(archive.get_ref()).with_context(writing)?;
        compressed
    };
    let elapsed = start.elapsed();
    pb.finish_and_clear();

    let ratio = length as f64 / compressed as f64;
    let speed = (length as f64 / 1_048_576.0) / elapsed.as_secs_f64();

    println!(
        "Compressed {} → {} bytes  ({:.4}×)  in {:.2?}  [{:.2} MB/s]",
        length, compressed, ratio, elapsed, speed
    );

    Ok(())
}

fn cmd_decompress(input: &Path, output: &Path) -> Result<()> {
    let source = Source::open(input, output)?;
    let pb = progress_bar(source.len(), "Decompressing");
    let start = Instant::now();

    // The archive is read twice. The first time every block is decoded and
    // checked and nothing is written; only an archive that passes is then
    // decoded into the output. Opening the output empties it, so this is
    // what lets a damaged archive leave the file that is there as it was.
    decompress_stream(source.reader()?, std::io::sink(), &LIMITS)
        .context("decompression failed")?;

    let target = File::create(output).with_context(|| format!("writing {}", output.display()))?;
    let info = decompress_stream(
        pb.wrap_read(source.reader()?),
        BufWriter::new(target),
        &LIMITS,
    )
    .context("decompression failed")?;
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

/// The input of `compress` or `decompress`: something that can be read
/// from its start more than once, and says how long it is.
///
/// An ordinary file is read from the disk, one block in memory at a time.
/// Two kinds of input are read whole into memory first, as every input was
/// before the tool worked in streams:
///
/// - one that is not an ordinary file (a pipe, `/dev/stdin`): it can be
///   read only once, and does not say how long it is, which an archive
///   holds in its header;
/// - one that is the same file as the output: opening the output empties
///   it.
enum Source {
    File(PathBuf, u64),
    Memory(Vec<u8>),
}

impl Source {
    fn open(input: &Path, output: &Path) -> Result<Self> {
        let reading = || format!("reading {}", input.display());
        let mut file = File::open(input).with_context(reading)?;
        let about = file.metadata().with_context(reading)?;
        if about.is_file() && !same_file(input, output) {
            return Ok(Source::File(input.to_path_buf(), about.len()));
        }
        let mut all = Vec::new();
        file.read_to_end(&mut all).with_context(reading)?;
        Ok(Source::Memory(all))
    }

    fn len(&self) -> u64 {
        match self {
            Source::File(_, length) => *length,
            Source::Memory(all) => all.len() as u64,
        }
    }

    /// The input from its start.
    fn reader(&self) -> Result<Box<dyn Read + '_>> {
        Ok(match self {
            Source::File(path, _) => Box::new(BufReader::new(
                File::open(path).with_context(|| format!("reading {}", path.display()))?,
            )),
            Source::Memory(all) => Box::new(&all[..]),
        })
    }
}

/// Whether the two paths name one file: by different spellings, through a
/// link, or as two names of the same file.
fn same_file(one: &Path, other: &Path) -> bool {
    let (Ok(a), Ok(b)) = (std::fs::metadata(one), std::fs::metadata(other)) else {
        // One of them is not there, so they are not the same.
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        a.dev() == b.dev() && a.ino() == b.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        match (std::fs::canonicalize(one), std::fs::canonicalize(other)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }
}

/// Whether `output` is an ordinary file or not there yet, and so can be
/// written to with going back in it. False for a pipe or a device.
fn is_ordinary_or_new(output: &Path) -> bool {
    std::fs::metadata(output).map_or(true, |about| about.is_file())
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
