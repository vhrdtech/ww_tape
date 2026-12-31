//! The times of a stretch: its ticks after the first, in the smallest of three forms ([super::stretch]).

use alloc::vec::Vec;

use super::stretch::StretchError;
use crate::varint::push_uvar;
use crate::varint::{Reader, uvar_len};

/// All gaps equal: the step alone.
const STEADY: u8 = 0;
/// A uvar per gap, in steps.
const GAPS: u8 = 1;
/// [GAPS] as one lz4 block.
const GAPS_LZ4: u8 = 2;
/// A bit per step.
const MARKS: u8 = 3;

/// Most bytes the gaps of a stretch take as uvars.
const GAPS_LEN_MAX: usize = 10 * super::STRETCH_CHANGES_MAX;
/// Fewest bytes an lz4 block can shrink: its last 5 bytes are literals and a match starts 12 before the end.
pub(super) const LZ4_MIN: usize = 13;

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while let Some(r) = a.checked_rem(b) {
        (a, b) = (b, r);
    }
    a
}

/// `later - earlier` as an unsigned distance, exact for `earlier <= later`.
pub(super) fn distance(earlier: i64, later: i64) -> u64 {
    later.wrapping_sub(earlier).cast_unsigned()
}

/// Write `raw` as an lz4 block into `out`, replacing its content; None where lz4 can't shrink it.
pub(super) fn lz4_block(raw: &[u8], out: &mut Vec<u8>) -> Option<usize> {
    if raw.len() < LZ4_MIN {
        return None;
    }
    out.clear();
    out.resize(lz4_flex::block::get_maximum_output_size(raw.len()), 0);
    let n = lz4_flex::block::compress_into(raw, out).ok()?;
    out.truncate(n);
    (uvar_len(crate::levels::stretch::wide(n)).saturating_add(n) < raw.len()).then_some(n)
}

/// Append `ticks` (ascending, two may be equal) after the first; returns the form's number.
pub(super) fn encode(
    ticks: &[i64],
    out: &mut Vec<u8>,
    raw: &mut Vec<u8>,
    packed: &mut Vec<u8>,
) -> u8 {
    let gaps = || {
        ticks
            .iter()
            .zip(ticks.iter().skip(1))
            .map(|(a, b)| distance(*a, *b))
    };
    let Some(first_gap) = gaps().next() else {
        return STEADY;
    };
    if gaps().all(|g| g == first_gap) {
        push_uvar(out, first_gap);
        return STEADY;
    }
    // some gap isn't 0, since they differ: the step is 1 and up
    let step = gaps().fold(0, gcd);
    push_uvar(out, step);
    raw.clear();
    let mut any_zero = false;
    let mut steps = 0u64;
    for g in gaps() {
        let n = g.checked_div(step).unwrap_or(0);
        any_zero |= n == 0;
        steps = steps.saturating_add(n);
        push_uvar(raw, n);
    }
    let marks = usize::try_from(steps.div_ceil(8)).unwrap_or(usize::MAX);
    let coded = lz4_block(raw, packed);
    let gaps_len = coded.map_or(raw.len(), |n| {
        uvar_len(super::stretch::wide(n)).saturating_add(n)
    });
    if !any_zero && marks < gaps_len {
        let at = out.len();
        out.resize(at.saturating_add(marks), 0);
        let mut position = 0u64;
        for g in gaps() {
            position = position.saturating_add(g.checked_div(step).unwrap_or(0));
            let bit = position.saturating_sub(1);
            let byte = usize::try_from(bit / 8)
                .ok()
                .and_then(|b| at.checked_add(b));
            if let Some(b) = byte.and_then(|b| out.get_mut(b)) {
                *b |= 1 << (bit % 8);
            }
        }
        return MARKS;
    }
    if let Some(n) = coded {
        push_uvar(out, super::stretch::wide(n));
        out.extend_from_slice(packed);
        return GAPS_LZ4;
    }
    out.extend_from_slice(raw);
    GAPS
}

/// Read the ticks of `n` changes from `first` to `last` in form `form` into `ticks`, replacing its content.
pub(super) fn decode(
    form: u8,
    r: &mut Reader<'_>,
    (n, first, last): (usize, i64, i64),
    ticks: &mut Vec<i64>,
    raw: &mut Vec<u8>,
) -> Result<(), StretchError> {
    ticks.clear();
    ticks.reserve(n);
    ticks.push(first);
    let after = n.checked_sub(1).ok_or(StretchError::Count)?;
    if after == 0 {
        return if form == STEADY && first == last {
            Ok(())
        } else {
            Err(StretchError::Ticks)
        };
    }
    if last < first {
        return Err(StretchError::Ticks);
    }
    let step = r.uvar().ok_or(StretchError::Short)?;
    let span = distance(first, last);
    match form {
        STEADY => {
            if step.checked_mul(super::stretch::wide(after)) != Some(span) {
                return Err(StretchError::Ticks);
            }
            let mut at = first;
            ticks.extend(
                core::iter::repeat_with(|| {
                    at = at.wrapping_add_unsigned(step);
                    at
                })
                .take(after),
            );
            Ok(())
        }
        GAPS => read_gaps(r, step, (after, first, last), ticks),
        GAPS_LZ4 => {
            let len = r
                .uvar_file()
                .ok_or(StretchError::Short)?
                .within(r.0.len())
                .map_err(StretchError::Bound)?;
            let block = r.take(len).ok_or(StretchError::Short)?;
            raw.resize(GAPS_LEN_MAX, 0);
            let n = lz4_flex::block::decompress_into(block, raw)
                .ok()
                .ok_or(StretchError::Lz4)?;
            let mut gaps = Reader(raw.get(..n).ok_or(StretchError::Lz4)?);
            read_gaps(&mut gaps, step, (after, first, last), ticks)?;
            if gaps.0.is_empty() {
                Ok(())
            } else {
                Err(StretchError::Trailing)
            }
        }
        _ => {
            let steps = span
                .checked_rem(step)
                .filter(|rest| *rest == 0)
                .and_then(|_| span.checked_div(step))
                .ok_or(StretchError::Ticks)?;
            read_marks(r, step, steps, (after, first), ticks)
        }
    }
}

/// `after` gaps of `step` ticks each, from `first`; the last one ends at `last`.
fn read_gaps(
    r: &mut Reader<'_>,
    step: u64,
    (after, first, last): (usize, i64, i64),
    ticks: &mut Vec<i64>,
) -> Result<(), StretchError> {
    let mut left = distance(first, last);
    let mut at = first;
    for _ in 0..after {
        let gap = r
            .uvar()
            .ok_or(StretchError::Short)?
            .checked_mul(step)
            .ok_or(StretchError::Ticks)?;
        left = left.checked_sub(gap).ok_or(StretchError::Ticks)?;
        // at most `last`, since `left` didn't pass 0
        at = at.wrapping_add_unsigned(gap);
        ticks.push(at);
    }
    if left == 0 {
        Ok(())
    } else {
        Err(StretchError::Ticks)
    }
}

/// `after` changes at the set bits of `steps` bits, bit i `i + 1` steps after `first`, the last bit set.
fn read_marks(
    r: &mut Reader<'_>,
    step: u64,
    steps: u64,
    (after, first): (usize, i64),
    ticks: &mut Vec<i64>,
) -> Result<(), StretchError> {
    let len = crate::FromFile::new(steps.div_ceil(8))
        .within(r.0.len())
        .map_err(StretchError::Bound)?;
    let bits = r.take(len).ok_or(StretchError::Short)?;
    let set: usize = bits
        .iter()
        .map(|b| usize::from(b.count_ones().to_le_bytes()[0]))
        .fold(0, usize::saturating_add);
    let last = steps.checked_sub(1).ok_or(StretchError::Ticks)?;
    let last_byte = bits.last().copied().unwrap_or(0);
    // the last change's bit is the highest one set
    if set != after || u64::from(last_byte.checked_ilog2().ok_or(StretchError::Ticks)?) != last % 8
    {
        return Err(StretchError::Ticks);
    }
    let mut base = first;
    for word in bits.chunks(8) {
        let mut b = [0u8; 8];
        for (d, s) in b.iter_mut().zip(word) {
            *d = *s;
        }
        let mut w = u64::from_le_bytes(b);
        while w != 0 {
            let steps_on = u64::from(w.trailing_zeros()).wrapping_add(1);
            // a set bit is at most the last, whose tick is `last`: neither product nor sum wraps
            ticks.push(base.wrapping_add_unsigned(steps_on.wrapping_mul(step)));
            w &= w.wrapping_sub(1);
        }
        base = base.wrapping_add_unsigned(step.wrapping_mul(64));
    }
    Ok(())
}
