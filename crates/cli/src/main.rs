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
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Cursor, Read};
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
    let (source, length) = open_with_length(input)?;

    let pb = progress_bar(length, "Compressing");

    let opts = CompressOptions {
        // A size that does not fit is given as it is; the library refuses it.
        block_size: block_kb.saturating_mul(1024),
        max_depth: depth,
        parallel: false,
    };

    let start = Instant::now();
    // One block of the file is in memory at a time, whatever its length.
    let result = write_output(output, |target| {
        compress_stream(pb.wrap_read(source), length, BufWriter::new(target), &opts)
            .context("compression failed")
    });
    let elapsed = start.elapsed();
    pb.finish_and_clear();
    let compressed = result?;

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
    let result = write_output(output, |target| {
        decompress_stream(
            pb.wrap_read(BufReader::new(source)),
            BufWriter::new(target),
            &LIMITS,
        )
        .context("decompression failed")
    });
    let elapsed = start.elapsed();
    pb.finish_and_clear();
    let info = result?;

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

/// The input of `compress`, and how long it is. An archive holds the
/// length of its input in its header, so it must be known before the first
/// byte is compressed.
///
/// An ordinary file says how long it is, and is then read one block at a
/// time. Anything else (a pipe, `/dev/stdin`) does not, and is read whole
/// first: that is the only way to learn its length.
fn open_with_length(input: &Path) -> Result<(Box<dyn Read>, u64)> {
    let reading = || format!("reading {}", input.display());
    let mut source = File::open(input).with_context(reading)?;
    let about = source.metadata().with_context(reading)?;
    if about.is_file() {
        return Ok((Box::new(BufReader::new(source)), about.len()));
    }
    let mut all = Vec::new();
    source.read_to_end(&mut all).with_context(reading)?;
    let length = all.len() as u64;
    Ok((Box::new(Cursor::new(all)), length))
}

/// Runs `work` with a file to write its result into, and puts that result
/// at `output` only when `work` has succeeded.
///
/// The result is written to a new file in the folder of `output` and given
/// `output`'s name at the end. So a command that fails leaves `output` as
/// it was, whether it was there before or not; and `compress a a` reads
/// all of `a` before anything takes its place.
///
/// What follows from writing a new file and not into the old one:
///
/// - The folder must allow new files, not only the file itself.
/// - A file that was there keeps its permissions, which are copied to the
///   new one. It does not keep its owner, nor its other names if it had
///   more than one (hard links): those go on naming the old content.
/// - A file that is read-only is refused, as writing into it would be.
/// - `output` given as a symbolic link stays a link: the file it leads to
///   is the one replaced.
///
/// An `output` that is there and is not an ordinary file (a device, a
/// pipe) is written to as it is, and is never replaced or removed.
fn write_output<T>(output: &Path, work: impl FnOnce(File) -> Result<T>) -> Result<T> {
    let writing = || format!("writing {}", output.display());

    // What is at `output` now, following a link to where it leads.
    let there = match std::fs::metadata(output) {
        Ok(about) => Some(about),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).with_context(writing),
    };
    let in_place = match &there {
        // A device or a pipe.
        Some(about) => !about.is_file(),
        // Nothing there, but a link by that name that leads nowhere yet:
        // writing through it makes the file it names.
        None => std::fs::symlink_metadata(output).is_ok(),
    };
    if in_place {
        let target = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(output)
            .with_context(writing)?;
        return work(target);
    }
    if there
        .as_ref()
        .is_some_and(|about| about.permissions().readonly())
    {
        anyhow::bail!("writing {}: the file is read-only", output.display());
    }

    // The file to replace: where a link leads, not the link.
    let place = match &there {
        Some(_) => std::fs::canonicalize(output).with_context(writing)?,
        None => output.to_path_buf(),
    };
    // A short name of its own, so that a long file name does not make it
    // too long, in the same folder, so that the rename cannot cross disks.
    let part = place.with_file_name(format!(".openpresser-{}.part", std::process::id()));
    let through = || {
        format!(
            "writing {} (through a new file, {})",
            output.display(),
            part.display()
        )
    };
    // `create_new`: a file of that name that is somebody else's is not ours
    // to write over, and nothing is removed below that this did not make.
    let target = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .with_context(through)?;

    let done = (|| {
        if let Some(about) = &there {
            std::fs::set_permissions(&part, about.permissions()).with_context(through)?;
        }
        let value = work(target)?;
        std::fs::rename(&part, &place).with_context(through)?;
        Ok(value)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    done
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
