//! A long stream through the writer and the reader, with the memory they
//! hold measured: it must not grow with the length of the stream.
//!
//! This file is its own test program, with an allocator that follows how
//! many bytes are held at once. The tests take a lock, so that only one of
//! them is measured at a time.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use openpresser::{compress_stream, decompress_stream, CompressOptions, DecodeLimits};

struct Following;

static HELD: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is passed on to the system allocator unchanged; the
// only addition is two numbers kept on the side.
unsafe impl GlobalAlloc for Following {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let held = HELD.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        MOST.fetch_max(held, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size >= layout.size() {
            let more = new_size - layout.size();
            let held = HELD.fetch_add(more, Ordering::Relaxed) + more;
            MOST.fetch_max(held, Ordering::Relaxed);
        } else {
            HELD.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Following = Following;

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The most bytes held at once while `work` runs, above what was held when
/// it began.
fn most_held<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let before = HELD.load(Ordering::Relaxed);
    MOST.store(before, Ordering::Relaxed);
    let result = work();
    (result, MOST.load(Ordering::Relaxed).saturating_sub(before))
}

/// A stream of a given length that is made as it is read, and can be made
/// again: text in changing order, with stretches of bytes that do not
/// compress, so that both kinds of block occur.
struct Made {
    left: u64,
    at: u64,
    state: u64,
}

impl Made {
    fn new(len: u64) -> Self {
        Self {
            left: len,
            at: 0,
            state: 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn next_byte(&mut self) -> u8 {
        const WORDS: &[u8] = b"it was the best of times it was the worst of times it was the age \
of wisdom it was the age of foolishness it was the epoch of belief ";
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        let random = self.state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        let at = self.at;
        self.at += 1;
        // Every eleventh stretch of 40,000 bytes is noise.
        if (at / 40_000) % 11 == 7 {
            (random >> 56) as u8
        } else {
            // Text, started again at a new place now and then.
            WORDS[((at + (at / 977) * 31) % WORDS.len() as u64) as usize]
        }
    }
}

impl Read for Made {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let now = (buf.len() as u64).min(self.left) as usize;
        for byte in &mut buf[..now] {
            *byte = self.next_byte();
        }
        self.left -= now as u64;
        Ok(now)
    }
}

/// Takes bytes and compares them with the stream made again.
struct Comparing {
    again: Made,
    taken: u64,
    differs: bool,
}

impl Write for Comparing {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for &byte in buf {
            if self.again.left == 0 || byte != self.again.next_byte() {
                self.differs = true;
            } else {
                self.again.left -= 1;
            }
        }
        self.taken += buf.len() as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Compresses a made stream of `len` bytes into a file and restores it,
/// and returns `(archive length, most held writing, most held reading)`.
fn there_and_back(len: u64, name: &str) -> (u64, usize, usize) {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let options = CompressOptions {
        parallel: false,
        ..CompressOptions::default()
    };

    let (archive_len, writing) = most_held(|| {
        let output = BufWriter::new(File::create(&path).unwrap());
        compress_stream(Made::new(len), len, output, &options).unwrap()
    });
    assert_eq!(archive_len, std::fs::metadata(&path).unwrap().len());

    let mut check = Comparing {
        again: Made::new(len),
        taken: 0,
        differs: false,
    };
    let (info, reading) = most_held(|| {
        let input = BufReader::new(File::open(&path).unwrap());
        decompress_stream(input, &mut check, &DecodeLimits::UNLIMITED).unwrap()
    });
    let _ = std::fs::remove_file(&path);

    assert_eq!(info.original_size, len);
    assert_eq!(check.taken, len);
    assert!(
        !check.differs && check.again.left == 0,
        "the stream came back changed"
    );
    (archive_len, writing, reading)
}

/// What one block at a time may hold, whatever the length: the block, its
/// coded form with room for the worst case, the match finder's three
/// tables of 256 KiB, the tokens of a block, the decode table, and the
/// directory (12 bytes for a block: 192 KiB for 1 GiB).
const MOST_ALLOWED: usize = 4 * 1024 * 1024;

/// Always run: 6 MiB, which is 96 blocks. Enough to see memory that grows
/// with every block.
#[test]
fn a_stream_of_many_blocks_is_held_one_block_at_a_time() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let (short_archive, short_writing, short_reading) = there_and_back(1 << 20, "short.ppmo");
    let (archive, writing, reading) = there_and_back(6 << 20, "longer.ppmo");

    assert!(archive > short_archive && archive < 6 << 20);
    assert!(writing < MOST_ALLOWED, "writing held {writing} bytes");
    assert!(reading < MOST_ALLOWED, "reading held {reading} bytes");
    // Six times the stream, and not much more held: the directory, 12
    // bytes for each of 80 more blocks, and nothing else.
    assert!(
        writing < short_writing + 64 * 1024 && reading < short_reading + 64 * 1024,
        "1 MiB: wrote with {short_writing}, read with {short_reading}; \
6 MiB: wrote with {writing}, read with {reading}"
    );
}

/// The card's measure: 1 GiB. It takes minutes and writes a large file
/// under `target/`, so it runs only when asked for, optimised:
///
/// ```sh
/// cargo test --release -p openpresser --test memory -- --ignored --nocapture
/// ```
///
/// `OPENPRESSER_STREAM_MIB` gives another length in MiB.
#[test]
#[ignore = "1 GiB: minutes, and a large file; run with --release -- --ignored"]
fn a_gibibyte_is_held_one_block_at_a_time() {
    let _one = ONE_AT_A_TIME.lock().unwrap();
    let mib: u64 = std::env::var("OPENPRESSER_STREAM_MIB")
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(1024);
    let started = std::time::Instant::now();
    let (archive, writing, reading) = there_and_back(mib << 20, "gibibyte.ppmo");
    println!(
        "{mib} MiB -> {archive} bytes in {:.0} s; most held: writing {writing} bytes, reading {reading} bytes",
        started.elapsed().as_secs_f64()
    );
    assert!(writing < MOST_ALLOWED, "writing held {writing} bytes");
    assert!(reading < MOST_ALLOWED, "reading held {reading} bytes");
}
