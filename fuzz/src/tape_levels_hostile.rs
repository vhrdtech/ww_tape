//! A ww_tape levels chunk and summary whose numbers take hostile values (ww_tape_fuzz::hostile::levels), every
//! stretch read.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| ww_tape_fuzz::targets::levels_hostile(data));
