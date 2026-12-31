//! ww_tape levels chunks: any bytes, then changes written, read back and read with a byte flipped.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| ww_tape_fuzz::targets::levels(data));
