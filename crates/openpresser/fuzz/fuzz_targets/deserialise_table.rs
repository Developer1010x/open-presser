//! The code table of a block, and then the bits read with it.
//!
//! A table that is accepted must be usable: reading tokens with it, from
//! whatever bytes follow, must answer too.

#![no_main]

use libfuzzer_sys::fuzz_target;
use openpresser::huffman::{decode_tokens, deserialise_table};

fuzz_target!(|data: &[u8]| {
    let Ok((table, used)) = deserialise_table(data) else {
        return;
    };
    assert!(used <= data.len());
    if let Ok(tokens) = decode_tokens(&table, &data[used..], 4096) {
        assert!(tokens.len() <= 4096);
    }
});
