//! Blocks: the unit a file is fetched and kept in.

use core::ops::Range;

use exact_units::Bytes;

/// Length of a block: a file is fetched and kept in blocks of this many bytes, the last one shorter.
pub const BLOCK_LEN: Bytes<u64> = Bytes::new(BLOCK);

/// [BLOCK_LEN], as offsets are counted.
pub(crate) const BLOCK: u64 = 256 << 10;

/// `n` as a `u64`.
pub(crate) fn wide(n: usize) -> u64 {
    const { assert!(usize::BITS <= u64::BITS, "a usize fits a u64") };
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// `n` as a `usize`, at most the largest one: a length to reserve or a place in a slice, which is checked there.
pub(crate) fn narrow(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

/// Where block `block` starts in its file.
pub(crate) fn start_of(block: u64) -> u64 {
    block.saturating_mul(BLOCK)
}

/// How many bytes block `block` has in a file of `len` bytes: 0 past its end.
pub(crate) fn len_in(block: u64, len: u64) -> u64 {
    len.saturating_sub(start_of(block)).min(BLOCK)
}

/// The blocks the bytes `range` lie in.
pub(crate) fn of_range(range: &Range<u64>) -> Range<u64> {
    if range.start >= range.end {
        return 0..0;
    }
    range.start / BLOCK..range.end.div_ceil(BLOCK)
}

/// The part of `range` in one block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub(crate) block: u64,
    /// The bytes wanted, from the block's start.
    pub(crate) within: Range<usize>,
    /// Where they go, from the range's start.
    pub(crate) at: Range<usize>,
}

impl Part {
    /// The bytes wanted, from the file's start.
    pub(crate) fn bytes(&self) -> Range<u64> {
        let origin = start_of(self.block);
        origin.saturating_add(wide(self.within.start))..origin.saturating_add(wide(self.within.end))
    }
}

/// `range` cut at the blocks' borders, in order.
pub(crate) fn parts(range: Range<u64>) -> impl Iterator<Item = Part> {
    of_range(&range).map(move |block| {
        let origin = start_of(block);
        let from = range.start.max(origin);
        let to = range.end.min(origin.saturating_add(BLOCK));
        Part {
            block,
            within: narrow(from.saturating_sub(origin))..narrow(to.saturating_sub(origin)),
            at: narrow(from.saturating_sub(range.start))..narrow(to.saturating_sub(range.start)),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_cover_a_range_once_in_order() {
        for range in [
            0..1,
            0..BLOCK,
            BLOCK - 1..BLOCK + 1,
            5..3 * BLOCK,
            3 * BLOCK..3 * BLOCK + 7,
        ] {
            let mut at = 0;
            for p in parts(range.clone()) {
                assert_eq!(p.at.start, at, "{range:?}");
                assert_eq!(p.at.len(), p.within.len(), "{range:?}");
                assert_eq!(
                    start_of(p.block) + wide(p.within.start),
                    range.start + wide(at),
                    "{range:?}"
                );
                at = p.at.end;
            }
            assert_eq!(wide(at), range.end - range.start, "{range:?}");
        }
        assert_eq!(parts(7..7).count(), 0);
    }

    #[test]
    fn the_last_block_is_shorter() {
        assert_eq!(len_in(0, 10), 10);
        assert_eq!(len_in(1, BLOCK + 3), 3);
        assert_eq!(len_in(1, BLOCK), 0);
        assert_eq!(len_in(0, 9 * BLOCK), BLOCK);
    }
}
