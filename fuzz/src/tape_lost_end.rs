//! A piece closed more than once that lost whole sectors: a resume goes on past them, keeps every byte and closes
//! whole, or leaves the piece as it is.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| ww_tape_fuzz::targets::lost_end(data));
