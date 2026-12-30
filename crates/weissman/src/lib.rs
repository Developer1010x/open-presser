//! Weissman score computation for PPMO against gzip (with zstd shown for
//! reference).
//!
//! The score is `W = α × (r / r_gzip) × (ln(s / s_gzip) + 1.0)`, where `r`
//! is PPMO's compression ratio and `s` its throughput in MB/s; the gzip
//! figures are measured on the same input. α is fixed at 1.0.
//!
//! Only compression is timed, so numbers are only comparable when produced
//! by the same build on the same machine.

use anyhow::{Context, Result};
use flate2::write::GzEncoder;
use flate2::Compression;
use openpresser::{compress, CompressOptions};
use std::io::Write;
use std::time::{Duration, Instant};

const ALPHA: f64 = 1.0;
const DISPLAY_WIDTH: usize = 54;

/// One engine's compression result on an input: how much it shrank it, and
/// how fast.
#[derive(Debug, Clone)]
pub struct BenchResult {
    /// Short label for the engine, e.g. `"PPMO"` or `"gzip"`.
    pub name: &'static str,
    /// Compressed size in bytes.
    pub compressed_bytes: usize,
    /// Compression ratio, `original_size / compressed_size`.
    pub ratio: f64,
    /// Compression throughput in megabytes per second (1 MB = 2²⁰ bytes).
    pub speed_mbs: f64,
}

impl BenchResult {
    /// Compression ratio formatted as e.g. `"1.4321×"`.
    pub fn ratio_str(&self) -> String {
        format!("{:.4}×", self.ratio)
    }
    /// Throughput formatted as e.g. `"42.00 MB/s"`.
    pub fn speed_str(&self) -> String {
        format!("{:.2} MB/s", self.speed_mbs)
    }
}

/// A full Weissman run: the three engines plus the resulting score.
#[derive(Debug, Clone)]
pub struct WeissmanScore {
    /// PPMO's own measurement.
    pub ppmo: BenchResult,
    /// gzip measurement that the Weissman score normalises against.
    pub gzip: BenchResult,
    /// zstd measurement shown for comparison; it does not affect `score`.
    pub zstd: BenchResult,
    /// The Weissman score of PPMO relative to gzip.
    pub score: f64,
}

/// Run PPMO, gzip, and zstd on `data` and compute the Weissman score.
///
/// Each engine is timed `iters` times (at least once); the average
/// time-per-run becomes its throughput. Compression only — decompression is
/// not measured.
///
/// ```
/// use weissman::compute_score;
///
/// let input = b"The quick brown fox jumps over the lazy dog. ".repeat(500);
/// let result = compute_score(&input, 1).unwrap();
/// assert!(result.ppmo.ratio > 1.0, "English text must shrink");
/// assert!(result.score.is_finite());
/// ```
pub fn compute_score(data: &[u8], iters: usize) -> Result<WeissmanScore> {
    let ppmo = bench("PPMO", data, iters, |d| {
        compress(d, &CompressOptions::default()).map_err(|e| anyhow::anyhow!("{}", e))
    })
    .context("PPMO bench")?;
    let gzip = bench("gzip", data, iters, gzip_compress).context("gzip bench")?;
    let zstd = bench("zstd", data, iters, |d| Ok(zstd::encode_all(d, 3)?)).context("zstd bench")?;

    let score = weissman(ppmo.ratio, ppmo.speed_mbs, gzip.ratio, gzip.speed_mbs);

    Ok(WeissmanScore {
        ppmo,
        gzip,
        zstd,
        score,
    })
}

fn weissman(r: f64, s: f64, r_gzip: f64, s_gzip: f64) -> f64 {
    if r_gzip == 0.0 || s_gzip == 0.0 {
        return 0.0;
    }
    ALPHA * (r / r_gzip) * ((s / s_gzip).ln() + 1.0)
}

/// Time a compressor on `data` over `iters` runs (a zero or one `iters`
/// becomes one), returning its ratio and throughput.
fn bench<F>(name: &'static str, data: &[u8], iters: usize, compressor: F) -> Result<BenchResult>
where
    F: Fn(&[u8]) -> Result<Vec<u8>>,
{
    let compressed = compressor(data)?; // untimed warm-up
    let elapsed = time_average(iters, || {
        compressor(data).expect("warm-up already succeeded");
    });
    let ratio = if compressed.is_empty() {
        1.0
    } else {
        data.len() as f64 / compressed.len() as f64
    };
    Ok(BenchResult {
        name,
        compressed_bytes: compressed.len(),
        ratio,
        speed_mbs: throughput_mbs(data.len(), elapsed),
    })
}

/// `data` as gzip makes it at its default level (6), on one thread.
pub fn gzip_compress(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

/// What [`gzip_compress`] made, restored.
pub fn gzip_decompress(packed: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(packed).read_to_end(&mut out)?;
    Ok(out)
}

/// `data` as zstd makes it at level 3, its default, on one thread.
pub fn zstd_compress(data: &[u8]) -> Result<Vec<u8>> {
    Ok(zstd::encode_all(data, 3)?)
}

/// What [`zstd_compress`] made, restored.
pub fn zstd_decompress(packed: &[u8]) -> Result<Vec<u8>> {
    Ok(zstd::decode_all(packed)?)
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

/// Print the Weissman score and the three engines' results as a box to stdout.
pub fn display_score(ws: &WeissmanScore) {
    let line = "─".repeat(DISPLAY_WIDTH);
    println!("┌{line}┐");
    println!("│{:^DISPLAY_WIDTH$}│", "  WEISSMAN SCORE  ");
    println!("├{line}┤");

    let header = format!(
        "{:<10} {:>10} {:>10} {:>12}",
        "Engine", "Ratio", "Speed", "Compressed"
    );
    println!("│  {header:<inner$}│", inner = DISPLAY_WIDTH - 2);
    println!("├{line}┤");

    for res in [&ws.ppmo, &ws.gzip, &ws.zstd] {
        let row = format!(
            "{:<10} {:>10} {:>10} {:>12}",
            res.name,
            res.ratio_str(),
            res.speed_str(),
            format!("{} B", res.compressed_bytes),
        );
        println!("│  {row:<inner$}│", inner = DISPLAY_WIDTH - 2);
    }

    println!("├{line}┤");
    println!("│{:^DISPLAY_WIDTH$}│", format!("  W = {:.6}  ", ws.score));
    println!("└{line}┘");
}
