//! End-to-end round-trip tests for the public `compress` / `decompress`
//! surface.

use openpresser::{compress, decompress, CompressOptions};

fn round_trip(data: &[u8], parallel: bool) {
    let opts = CompressOptions {
        parallel,
        ..Default::default()
    };
    let compressed = compress(data, &opts).expect("compress failed");
    let recovered = decompress(&compressed).expect("decompress failed");
    assert_eq!(
        recovered,
        data,
        "round-trip failed for {} bytes (parallel={})",
        data.len(),
        parallel
    );
}

#[test]
fn empty() {
    round_trip(b"", false);
    round_trip(b"", true);
}

#[test]
fn zeros() {
    round_trip(&vec![0u8; 100_000], false);
    round_trip(&vec![0u8; 100_000], true);
}

#[test]
fn random_data() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut data = Vec::with_capacity(50_000);
    for i in 0u64..50_000 {
        let mut h = DefaultHasher::new();
        i.hash(&mut h);
        data.push(h.finish() as u8);
    }
    round_trip(&data, false);
    round_trip(&data, true);
}

#[test]
fn text_data() {
    let text = b"The quick brown fox jumps over the lazy dog. \
                 OpenPresser compression is the best. \
                 Middle-out algorithm beats all others. "
        .repeat(1000);
    round_trip(&text, false);
    round_trip(&text, true);
}

#[test]
fn single_byte() {
    round_trip(b"X", false);
}

#[test]
fn parallel_equals_sequential() {
    let data: Vec<u8> = (0..200_000u64)
        .map(|i| (i.wrapping_mul(6364136223846793005) >> 56) as u8)
        .collect();

    let seq_opts = CompressOptions {
        parallel: false,
        ..Default::default()
    };
    let par_opts = CompressOptions {
        parallel: true,
        ..Default::default()
    };

    let seq_compressed = compress(&data, &seq_opts).unwrap();
    let par_compressed = compress(&data, &par_opts).unwrap();

    // Decompressed output must be identical even if compressed bytes differ.
    let seq_out = decompress(&seq_compressed).unwrap();
    let par_out = decompress(&par_compressed).unwrap();
    assert_eq!(seq_out, par_out);
    assert_eq!(seq_out, data);
}

#[test]
fn multi_block() {
    round_trip(&vec![0xABu8; 200_000], false);
}

/// The sample text that ships with the repository. The path reaches out of
/// the crate, so the file is absent from a packaged (`cargo publish`) copy;
/// in that case the two Dickens tests skip themselves rather than fail. In a
/// clone from the repository the file is always present.
fn dickens() -> Option<Vec<u8>> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/dickens.txt");
    std::fs::read(path).ok()
}

#[test]
fn dickens_file_round_trip() {
    let Some(data) = dickens() else {
        eprintln!("skipping: testdata/dickens.txt is outside the packaged crate");
        return;
    };
    round_trip(&data, false);
    round_trip(&data, true);
}

#[test]
fn dickens_file_round_trip_via_file() {
    // Mimics the CLI: compress, write to a file, read it back, decompress.
    let Some(data) = dickens() else {
        eprintln!("skipping: testdata/dickens.txt is outside the packaged crate");
        return;
    };
    let compressed = compress(&data, &CompressOptions::default()).expect("compress failed");

    // A file of this test run's own, in the system's temporary folder.
    // `create_new` makes it and fails if the name is there already, so the
    // test never writes into a file, or through a link, that it did not make
    // itself. The time in the name keeps two runs apart where process ids
    // can repeat, as between containers that share a folder.
    use std::io::Write;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "openpresser-roundtrip-{}-{nanos}.ppmo",
        std::process::id()
    ));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .and_then(|mut file| file.write_all(&compressed))
        .expect("write failed");
    let read_back = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    let read_back = read_back.expect("read failed");

    assert_eq!(compressed, read_back, "file I/O corrupted data");

    let recovered = decompress(&read_back).expect("decompress of file data failed");
    assert_eq!(recovered, data, "round-trip via file failed");
}

#[test]
fn dickens_with_default_options() {
    let Some(original) = dickens() else {
        eprintln!("skipping: testdata/dickens.txt is outside the packaged crate");
        return;
    };
    let compressed = compress(&original, &CompressOptions::default()).expect("compression failed");
    assert!(
        compressed.len() < original.len(),
        "English text must shrink"
    );
    let recovered = decompress(&compressed).expect("decompress failed");
    assert_eq!(recovered.len(), original.len(), "length mismatch");
    assert_eq!(recovered, original, "data mismatch");
}
