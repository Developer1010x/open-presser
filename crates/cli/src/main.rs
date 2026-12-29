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
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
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
    // Options the library refuses are refused before anything is read.
    openpresser::compress(&[], &opts).context("compression failed")?;

    let reading = || format!("reading {}", input.display());
    let mut source = File::open(input).with_context(reading)?;
    // An archive holds the length of its input in its header, so it must be
    // known before the first byte is compressed. An ordinary file says how
    // long it is. Anything else (a pipe, `/dev/stdin`) is copied to a file
    // of our own first, which is how its length is learnt. So is a file
    // that says it is empty: some that say so are not (those under `/proc`
    // are made as they are read), and an empty one costs nothing to copy.
    let about = source.metadata().with_context(reading)?;
    let mut spooled;
    let length = if about.is_file() && about.len() > 0 {
        about.len()
    } else {
        spooled = Scratch::near(output)?;
        let length = std::io::copy(&mut source, spooled.file()).with_context(reading)?;
        spooled.rewind()?;
        source = spooled.take_file();
        length
    };

    let pb = progress_bar(length, "Compressing");
    let start = Instant::now();

    // The archive is made in a file of our own, one block of the input in
    // memory at a time. Bytes added to the input after its length was read
    // are not part of it.
    let mut made = Scratch::near(output)?;
    let compressed = compress_stream(
        pb.wrap_read(BufReader::new(source).take(length)),
        length,
        BufWriter::new(made.file()),
        &opts,
    )
    .context("compression failed")?;
    // Only a finished archive reaches the output.
    made.copy_to(output)?;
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
    // The directory says how long the archive is; a file must be that long.
    // A pipe does not say how long it is, and is not asked.
    if is_file && info.compressed_size != length {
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
/// It also means the input is read once and to its end before the output
/// is opened, so the two may be the same file, by any name.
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
        let beside = match output.parent() {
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
    /// only whole copy of the result, and with input and output the same
    /// file, the only copy of anything. It is then kept, and the error
    /// says where it is.
    fn copy_to(&mut self, output: &Path) -> Result<()> {
        self.file()
            .flush()
            .with_context(|| format!("writing {}", self.path.display()))?;
        self.rewind()?;
        let writing = || format!("writing {}", output.display());
        let mut target = File::create(output).with_context(writing)?;
        let copied = std::io::copy(self.file(), &mut target)
            .and_then(|_| target.flush())
            .with_context(writing);
        // A device or a pipe had nothing in it to lose, and the input is
        // still there: nothing to keep for.
        if copied.is_err() && !is_device_or_pipe(output) {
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
