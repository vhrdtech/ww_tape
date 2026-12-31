//! One plane of a stretch's levels, in the smallest of four forms ([super::stretch]).

use alloc::vec::Vec;

use super::SignalWidth;
use super::stretch::{StretchError, wide};
use super::ticks::lz4_block;
use crate::bitpack::{GROUP, PADDING, Width, packed_len};
use crate::varint::push_uvar;
use crate::varint::{Reader, uvar_len};

/// Every bit 0: no bytes.
const ZERO: u8 = 0;
/// `width` bits a change up to 64 wires, whole bytes a change above.
const PACKED: u8 = 1;
/// Whole bytes a change, as one lz4 block.
const LZ4: u8 = 2;
/// Groups of 128 changes: the first value, the least difference, and each difference over it bit-packed.
const DIFFERENCES: u8 = 3;

/// Bytes of the planes a stretch holds at most, in whole bytes a change.
const RAW_MAX: usize = super::STRETCH_BITS_MAX / 8 + super::STRETCH_CHANGES_MAX;

/// The width of signals of up to 64 wires.
fn narrow(width: SignalWidth) -> Option<Width> {
    u32::try_from(width.wires())
        .ok()
        .and_then(|w| Width::new(w).ok())
}

/// Append each level's first `width.bytes()` bytes of `plane` to `raw`, replacing its content.
fn whole_bytes(width: SignalWidth, plane: &[u64], raw: &mut Vec<u8>) {
    raw.clear();
    let bytes = width.bytes();
    for level in plane.chunks(width.words()) {
        raw.extend(level.iter().flat_map(|w| w.to_le_bytes()).take(bytes));
    }
}

/// `v` of `width` bits in two's complement.
fn signed(v: u64, width: Width) -> i64 {
    let up = 64u32.saturating_sub(width.bits());
    v.unbounded_shl(up).cast_signed().unbounded_shr(up)
}

/// The least of the differences of `group` and the width the others over it take.
fn differences(group: &[u64], width: Width) -> (i64, Width) {
    let (least, most) =
        steps(group, width).fold((i64::MAX, i64::MIN), |(lo, hi), d| (lo.min(d), hi.max(d)));
    if least > most {
        return (0, Width::ZERO);
    }
    (least, Width::of(super::ticks::distance(least, most)))
}

/// The differences between the values of `group`, as signed numbers of `width` bits.
fn steps(group: &[u64], width: Width) -> impl Iterator<Item = i64> + '_ {
    group
        .iter()
        .zip(group.iter().skip(1))
        .map(move |(a, b)| signed(b.wrapping_sub(*a), width))
}

/// Append `plane`, the levels of a signal of `width`; returns the form's number.
pub(super) fn encode(
    width: SignalWidth,
    plane: &[u64],
    out: &mut Vec<u8>,
    raw: &mut Vec<u8>,
    packed: &mut Vec<u8>,
) -> u8 {
    if plane.iter().all(|w| *w == 0) {
        return ZERO;
    }
    whole_bytes(width, plane, raw);
    let bits = narrow(width);
    let plain_len = bits.map_or(raw.len(), |w| packed_len(plane.len(), w.bits()));
    let lz4_len =
        lz4_block(raw, packed).map_or(usize::MAX, |n| uvar_len(wide(n)).saturating_add(n));
    let group_head = width.bytes().saturating_mul(2).saturating_add(1);
    let differences_len = bits.filter(|w| w.bits() > 1).map_or(usize::MAX, |w| {
        plane
            .chunks(GROUP)
            .map(|g| {
                let (_, d) = differences(g, w);
                packed_len(g.len().saturating_sub(1), d.bits()).saturating_add(group_head)
            })
            .fold(0, usize::saturating_add)
    });
    if differences_len < plain_len.min(lz4_len)
        && let Some(w) = bits
    {
        for g in plane.chunks(GROUP) {
            let (least, d) = differences(g, w);
            let first = g.first().copied().unwrap_or(0);
            out.extend(first.to_le_bytes().into_iter().take(width.bytes()));
            let low = least.cast_unsigned();
            out.extend(low.to_le_bytes().into_iter().take(width.bytes()));
            out.extend(d.bits().to_le_bytes().into_iter().take(1));
            pack(
                out,
                d,
                g.len().saturating_sub(1),
                steps(g, w).map(|s| super::ticks::distance(least, s)),
            );
        }
        return DIFFERENCES;
    }
    if lz4_len < plain_len {
        push_uvar(out, wide(packed.len()));
        out.extend_from_slice(packed);
        return LZ4;
    }
    match bits {
        Some(w) => pack(out, w, plane.len(), plane.iter().copied()),
        None => out.extend_from_slice(raw),
    }
    PACKED
}

/// Append the `n` values `vals` at `width`.
fn pack(out: &mut Vec<u8>, width: Width, n: usize, vals: impl Iterator<Item = u64>) {
    let at = out.len();
    out.resize(at.saturating_add(packed_len(n, width.bits())), 0);
    let packed = out.get_mut(at..).map(|o| width.pack(o, vals));
    debug_assert!(
        n == 0 || matches!(packed, Some(Ok(_))),
        "the bytes were made for the values"
    );
}

/// Read `n` levels of a signal of `width` in form `form` into `plane`, replacing its content.
///
/// Bits past the width are left for [Planes::check](super::Planes::check).
pub(super) fn decode(
    form: u8,
    width: SignalWidth,
    n: usize,
    r: &mut Reader<'_>,
    plane: &mut Vec<u64>,
    raw: &mut Vec<u8>,
) -> Result<(), StretchError> {
    plane.clear();
    let words = n.saturating_mul(width.words());
    match (form, narrow(width)) {
        (ZERO, _) => {
            plane.resize(words, 0);
            Ok(())
        }
        (PACKED, Some(w)) => {
            let bytes = r.take(packed_len(n, w.bits())).ok_or(StretchError::Short)?;
            plane.reserve(words.next_multiple_of(GROUP));
            unpack(bytes, w, n, raw, |v| plane.push(v));
            Ok(())
        }
        (PACKED, None) => {
            let bytes = r
                .take(n.saturating_mul(width.bytes()))
                .ok_or(StretchError::Short)?;
            to_words(width, bytes, plane);
            Ok(())
        }
        (LZ4, _) => {
            let len = r
                .uvar_file()
                .ok_or(StretchError::Short)?
                .within(r.0.len())
                .map_err(StretchError::Bound)?;
            let block = r.take(len).ok_or(StretchError::Short)?;
            // a stretch's changes times its width are capped (Stretch::check)
            raw.resize(n.saturating_mul(width.bytes()).min(RAW_MAX), 0);
            match lz4_flex::block::decompress_into(block, raw) {
                Ok(len) if len == raw.len() => {
                    to_words(width, raw, plane);
                    Ok(())
                }
                _ => Err(StretchError::Lz4),
            }
        }
        (DIFFERENCES, Some(w)) if w.bits() > 1 => {
            plane.reserve(words);
            read_differences(width, w, n, r, plane, raw)
        }
        _ => Err(StretchError::Form),
    }
}

/// The `n` values packed at `width` in `bytes`, handed to `each` in order.
fn unpack(bytes: &[u8], width: Width, n: usize, raw: &mut Vec<u8>, mut each: impl FnMut(u64)) {
    // the kernels load past a group's end: a copy with padding keeps them on their fast path
    raw.clear();
    raw.extend_from_slice(bytes);
    raw.resize(bytes.len().saturating_add(PADDING), 0);
    let group_len = packed_len(GROUP, width.bits());
    let mut left = n;
    let mut at = 0usize;
    let mut group = [0u64; GROUP];
    while left != 0 {
        width.unpack_u64(raw.get(at..).unwrap_or_default(), &mut group);
        let here = left.min(GROUP);
        group.iter().take(here).for_each(|v| each(*v));
        left = left.saturating_sub(here);
        at = at.saturating_add(group_len);
    }
}

fn read_differences(
    width: SignalWidth,
    bits: Width,
    n: usize,
    r: &mut Reader<'_>,
    plane: &mut Vec<u64>,
    raw: &mut Vec<u8>,
) -> Result<(), StretchError> {
    let mask = width.last_mask();
    let mut left = n;
    while left != 0 {
        let here = left.min(GROUP);
        let first = r.take(width.bytes()).ok_or(StretchError::Short)?;
        let least = r.take(width.bytes()).ok_or(StretchError::Short)?;
        let [d] = *r.take(1).ok_or(StretchError::Short)? else {
            return Err(StretchError::Short);
        };
        let d = Width::from_file(crate::FromFile::new(d)).map_err(StretchError::Bound)?;
        if d > bits {
            return Err(StretchError::Form);
        }
        let (mut at, least) = (word(first), word(least));
        plane.push(at);
        let after = here.saturating_sub(1);
        let packed = r
            .take(packed_len(after, d.bits()))
            .ok_or(StretchError::Short)?;
        unpack(packed, d, after, raw, |over| {
            at = at.wrapping_add(least).wrapping_add(over) & mask;
            plane.push(at);
        });
        left = left.saturating_sub(here);
    }
    Ok(())
}

/// Up to 8 bytes as a number.
fn word(bytes: &[u8]) -> u64 {
    let mut b = [0u8; 8];
    for (d, s) in b.iter_mut().zip(bytes) {
        *d = *s;
    }
    u64::from_le_bytes(b)
}

/// Levels of whole bytes as words.
fn to_words(width: SignalWidth, bytes: &[u8], plane: &mut Vec<u64>) {
    for level in bytes.chunks(width.bytes()) {
        plane.extend(level.chunks(8).map(word));
    }
}
