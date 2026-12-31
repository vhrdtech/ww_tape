//! A resume past bytes the sink refuses to cut: the pad after them, and the torn ends such a pad was written behind.
//!
//! The bytes of the torn end stay, then FFh bytes up to the next multiple of [Layout::resume_align], where the writer
//! goes on. Readers take both for one gap ([Layout::gap_max]). The pad is FFh and not zero, since zeros at the end of
//! a file say which write a crash cut off ([super::torn_end]): behind an FFh pad the torn end reads as it did before
//! the pad. A crash may tear the pad, or the first block after it, so a stretch may hold several torn ends, each
//! after its pad.

use alloc::vec;

use super::{SECTOR_LEN, block_len, torn_end, window_of};
use crate::reader::wide;
use crate::sink::{TapeSink, sink_err};
use crate::writer::WriteError;
use crate::{BlockKind, GAP_CHECKS_MAX, HEADER_LEN, Layout, MAGIC};

/// What the pad is filled with: blank to a reader, and never what a cut-off write leaves.
const PAD: u8 = 0xFF;

/// The first multiple of `align` past `at`; None past `u64::MAX` or with `align` 0.
fn next_place(at: u64, align: u64) -> Option<u64> {
    at.checked_div(align)?.checked_add(1)?.checked_mul(align)
}

/// Whether the bytes of `src` at `at`, at most a magic and not past `size`, start as a block does.
fn starts_block<S: TapeSink>(src: &S, at: u64, size: u64) -> Result<bool, WriteError<S::Error>> {
    let n = usize::try_from(size.saturating_sub(at)).map_or(MAGIC.len(), |n| n.min(MAGIC.len()));
    let mut got = [0u8; MAGIC.len()];
    let got = got.get_mut(..n).unwrap_or_default();
    src.read_at(at, got)
        .map_err(sink_err("reading back a resume place"))?;
    Ok(n > 0 && MAGIC.starts_with(got))
}

/// Whether a resume went on at `at` in `src`, before `end`: a block that is no append head on a resume place, the pad
/// before it.
pub(super) fn went_on_at<S: TapeSink>(
    src: &S,
    at: u64,
    end: u64,
    align: u64,
) -> Result<bool, WriteError<S::Error>> {
    let Some(before) = at
        .checked_sub(1)
        .filter(|_| at.checked_rem(align) == Some(0))
    else {
        return Ok(false);
    };
    if end.saturating_sub(at) < wide(HEADER_LEN) {
        return Ok(false);
    }
    // the pad's last byte, then the block's header
    let mut got = [0u8; 1 + HEADER_LEN];
    src.read_at(before, &mut got)
        .map_err(sink_err("reading back a resume place"))?;
    let (last, header) = got.split_at(1);
    Ok(last == [PAD]
        && header.starts_with(&MAGIC)
        && header.get(5).copied().map(BlockKind::from_u8) != Some(BlockKind::AppendHead))
}

/// The first place inside the bytes of `src` from `at` to `end` where a resume went on ([went_on_at]), the piece `size`
/// bytes long.
pub(super) fn went_on_in<S: TapeSink>(
    src: &S,
    at: u64,
    end: u64,
    size: u64,
    align: u64,
) -> Result<Option<u64>, WriteError<S::Error>> {
    // each place read lies in the step the caller passes over
    let mut place = next_place(at, align);
    while let Some(p) = place.filter(|p| *p < end) {
        if went_on_at(src, p, size, align)? {
            return Ok(Some(p));
        }
        place = next_place(p, align);
    }
    Ok(None)
}

/// Where the piece in `sink` goes on when the bytes from `from` to `size` stay as a gap of `layout`: `size` itself
/// where a pad ends there already, else the next resume place after it. None where a reader would not find a block
/// there: past the longest gap, on places that lie elsewhere in the file than in the piece, or with
/// [GAP_CHECKS_MAX] starts of torn blocks before it, the most a reader checks.
pub(super) fn place_after<S: TapeSink>(
    sink: &S,
    from: u64,
    size: u64,
    layout: &Layout,
) -> Result<Option<u64>, WriteError<S::Error>> {
    let align = u64::from(layout.resume_align.get());
    let on_place = |at: u64| at.checked_rem(align) == Some(0);
    if !on_place(sink.base()) {
        return Ok(None);
    }
    let padded = on_place(size) && pad_start(sink, from, size)? < size;
    let Some(to) = (if padded {
        Some(size)
    } else {
        next_place(size, align)
    }) else {
        return Ok(None);
    };
    if to.saturating_sub(from) > u64::from(layout.gap_max.get()) {
        return Ok(None);
    }
    // at most GAP_PROBES_MAX places lie in a gap of a valid layout
    let mut torn = 0;
    let mut place = next_place(from, align);
    while let Some(at) = place.filter(|at| *at < size) {
        if starts_block(sink, at, size)? {
            torn = u32::saturating_add(torn, 1);
        }
        place = next_place(at, align);
    }
    Ok((torn < GAP_CHECKS_MAX).then_some(to))
}

/// Append the pad from `size`, the end of the bytes, to `to`.
pub(super) fn fill<S: TapeSink>(
    sink: &mut S,
    size: u64,
    to: u64,
) -> Result<(), WriteError<S::Error>> {
    let mut left = to.saturating_sub(size);
    let pad = [PAD; 4096];
    while left > 0 {
        let n = usize::try_from(left).map_or(pad.len(), |n| n.min(pad.len()));
        sink.write_all(pad.get(..n).unwrap_or_default())
            .map_err(sink_err("padding past a torn end"))?;
        left = left.saturating_sub(wide(n));
    }
    Ok(())
}

/// Where the [PAD] bytes that run to `end` in `src` start, not before `from`.
fn pad_start<S: TapeSink>(src: &S, from: u64, end: u64) -> Result<u64, WriteError<S::Error>> {
    let mut window = vec![0u8; 4096];
    let mut end = end;
    while end > from {
        let n =
            usize::try_from(end.saturating_sub(from)).map_or(window.len(), |n| n.min(window.len()));
        let start = end.saturating_sub(wide(n));
        let w = window.get_mut(..n).unwrap_or_default();
        src.read_at(start, w)
            .map_err(sink_err("reading back a pad"))?;
        if let Some(last) = w.iter().rposition(|b| *b != PAD) {
            return Ok(start.saturating_add(wide(last)).saturating_add(1));
        }
        end = start;
    }
    Ok(from)
}

/// [torn_end] of the bytes of `src` from `from` to `size`, which a resume that could not cut may have padded in a
/// `layout` with gaps: each stretch up to a pad is judged as the end of the file it was. A pad ends at `size`, or at a
/// resume place where a block starts.
pub(super) fn torn_end_padded<S: TapeSink>(
    src: &S,
    from: u64,
    size: u64,
    layout: &Layout,
) -> Result<Option<u64>, WriteError<S::Error>> {
    if layout.gap_max.get() == 0 {
        return torn_end(src, from, size);
    }
    let align = u64::from(layout.resume_align.get());
    each_padded(src, from, size, align, |start, pad, _| {
        torn_end(src, start, pad)
    })
}

/// Whether the bytes of `src` from `from` to `to`, where a good block or the end of the piece follows, are torn ends a
/// resume wrote on behind in a `layout` with gaps, each before its pad, and not damage. Where a block's last sectors
/// read as a pad does (FFh, an erased flash) up to a block on a resume place, it is taken for damage.
pub(crate) fn torn_and_padded<S: TapeSink>(
    src: &S,
    from: u64,
    to: u64,
    layout: &Layout,
) -> Result<bool, WriteError<S::Error>> {
    let align = u64::from(layout.resume_align.get());
    // a longer stretch is no gap, and stays unread here
    if to.saturating_sub(from) > u64::from(layout.gap_max.get())
        || to.checked_rem(align) != Some(0)
        || pad_start(src, from, to)? == to
    {
        return Ok(false);
    }
    let damaged = each_padded(src, from, to, align, |start, pad, end| {
        Ok(match torn_end(src, start, pad)? {
            Some(at) => Some(at),
            None => erased(src, start, pad, end)?.then_some(start),
        })
    })?;
    Ok(damaged.is_none())
}

/// Whether the FFh bytes from `pad` to `to` in `src` may be erased sectors of a block rather than a pad behind the torn
/// record of the bytes from `start`: they start on a sector of the file, and no record cut off there reaches past `to`.
fn erased<S: TapeSink>(
    src: &S,
    start: u64,
    pad: u64,
    to: u64,
) -> Result<bool, WriteError<S::Error>> {
    if src.base().saturating_add(pad).checked_rem(SECTOR_LEN) != Some(0) {
        return Ok(false);
    }
    let mut at = start;
    while pad.saturating_sub(at) >= wide(HEADER_LEN) {
        let mut header = [0u8; HEADER_LEN];
        src.read_at(at, &mut header)
            .map_err(sink_err("reading back a header before a pad"))?;
        let Ok(len) = block_len(&header) else {
            return Ok(true);
        };
        // a block is never empty
        at = at.saturating_add(wide(len.max(1)));
        if at > pad {
            return Ok(at <= to);
        }
    }
    Ok(true)
}

/// `judge` each stretch of the bytes of `src` from `from` to `size` up to its pad, given where it starts, where its pad
/// starts and where the pad ends: at `size`, or at a multiple of `align` where a block starts. The first answer ends it.
fn each_padded<S: TapeSink>(
    src: &S,
    from: u64,
    size: u64,
    align: u64,
    mut judge: impl FnMut(u64, u64, u64) -> Result<Option<u64>, WriteError<S::Error>>,
) -> Result<Option<u64>, WriteError<S::Error>> {
    let mut start = from;
    let mut window = window_of(size.saturating_sub(from));
    let most = window.len();
    let mut at = from;
    // a pad's last byte, then a block's start on a resume place: looked for a window at a time
    while at < size {
        let n = usize::try_from(size.saturating_sub(at)).map_or(most, |n| n.min(most));
        let w = window.get_mut(..n).unwrap_or_default();
        src.read_at(at, w)
            .map_err(sink_err("reading back the bytes a resume cuts off"))?;
        for i in w
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == PAD)
            .map(|(i, _)| i)
        {
            let place = at.saturating_add(wide(i)).saturating_add(1);
            if place < size
                && place.checked_rem(align) == Some(0)
                && starts_block(src, place, size)?
            {
                if let Some(offset) = judge(start, pad_start(src, start, place)?, place)? {
                    return Ok(Some(offset));
                }
                start = place;
            }
        }
        at = at.saturating_add(wide(n.max(1)));
    }
    judge(start, pad_start(src, start, size)?, size)
}
