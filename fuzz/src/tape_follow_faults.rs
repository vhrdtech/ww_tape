//! A follower whose files fail it: failing and short reads, files replaced and removed while the writer writes on. Every
//! block of a piece comes once and in order, all of one recording.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| ww_tape_fuzz::targets::follow_faults(data));
