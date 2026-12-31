//! Runs of up to 64 bits at any bit of a byte slice, LSB first.

/// The low `n` bits, `n` at most 64.
fn low(n: usize) -> u64 {
    match n {
        64.. => u64::MAX,
        n => (1u64 << n).wrapping_sub(1),
    }
}

/// The 9 bytes from the one holding bit `at`, as far as `bytes` reach.
fn window(at: usize) -> (core::ops::Range<usize>, usize) {
    let byte = at / 8;
    (byte..byte.saturating_add(9), at % 8)
}

/// `n` bits (at most 64) from bit `at`; bits past the end read 0.
pub(super) fn get(bytes: &[u8], at: usize, n: usize) -> u64 {
    let (range, shift) = window(at);
    let mut b = [0u8; 16];
    for (d, s) in b.iter_mut().zip(bytes.iter().skip(range.start).take(9)) {
        *d = *s;
    }
    let [w, _]: [u64; 2] = zerocopy::transmute!((u128::from_le_bytes(b) >> shift).to_le_bytes());
    u64::from_le(w) & low(n)
}

/// Set the bits of `v` (`n` of them, at most 64, none above set) from bit `at`; bits past the end are left out.
pub(super) fn set(bytes: &mut [u8], at: usize, v: u64) {
    let (range, shift) = window(at);
    let b = (u128::from(v) << shift).to_le_bytes();
    for (d, s) in bytes.iter_mut().skip(range.start).zip(b).take(9) {
        *d |= s;
    }
}
