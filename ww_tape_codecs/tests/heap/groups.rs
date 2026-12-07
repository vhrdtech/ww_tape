//! The allocations of the columns packed in groups of 128: starts, durations, flags and lengths.

use ww_tape_codecs::lengths::encode_lengths;
use ww_tape_codecs::times::{encode_durations, encode_flags, encode_starts};
use ww_tape_testalloc::thread_heap_of;

/// Items of an events chunk.
const ITEMS: usize = 4096;

/// Allocations `f` makes on this thread, the column it returns dropped inside.
fn allocations_of<T>(f: impl FnOnce() -> T) -> u64 {
    let ((), heap) = thread_heap_of(|| drop(f()));
    heap.allocations
}

/// xorshift64*: bursty values without a dependency.
fn noise(n: usize, seed: u64) -> Vec<u64> {
    let mut x = seed;
    (0..n)
        .map(|_| {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            x.wrapping_mul(0x2545_f491_4f6c_dd1d)
        })
        .collect()
}

/// Each column of a 4096-item chunk takes one allocation for its bytes, and one more to give back what its bound
/// reserved: none per group.
#[test]
fn a_column_allocates_no_vector_per_group() {
    let r = noise(ITEMS, 7);
    let mut t = 0i64;
    let starts: Vec<i64> = r
        .iter()
        .map(|v| {
            // bursts: mostly 1 to 16 ticks apart, now and then a gap of up to a million
            t += if v % 61 == 0 {
                (v >> 40) as i64
            } else {
                (v % 16 + 1) as i64
            };
            t
        })
        .collect();
    let durations: Vec<u64> = r.iter().map(|v| v >> 50).collect();
    let flags: Vec<u32> = r.iter().map(|v| (v >> 59) as u32).collect();
    let lengths: Vec<u32> = r.iter().map(|v| (v >> 54) as u32).collect();
    let got = [
        ("starts", allocations_of(|| encode_starts(&starts).unwrap())),
        (
            "durations",
            allocations_of(|| encode_durations(&durations).unwrap()),
        ),
        ("flags", allocations_of(|| encode_flags(&flags).unwrap())),
        (
            "lengths",
            allocations_of(|| encode_lengths(&lengths).unwrap()),
        ),
    ];
    let want = 2;
    assert!(
        got.iter().all(|(_, n)| *n <= want),
        "allocations of {ITEMS} items: {got:?}, want at most {want} each"
    );
}
