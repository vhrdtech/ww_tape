//! [check_ranges]: what the home checks of a request for ranges before it reads a byte.
//!
//! The home trusts no request: it may come from another version of the application or from no such program at all.

use core::error::Error;
use core::fmt;
use core::ops::Range;

use exact_units::Bytes;

/// Most ranges in one request.
pub const RANGES_MAX: usize = 1024;
/// Most bytes in the answer to one request for ranges, 4 MiB.
pub const ANSWER_LEN_MAX: Bytes<u64> = Bytes::new(ANSWER);

/// [ANSWER_LEN_MAX], as offsets are counted.
pub(crate) const ANSWER: u64 = 4 << 20;

/// Why a request for ranges is refused.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RangesRefused {
    /// It asks for no range.
    None,
    /// It asks for this many ranges, past [RANGES_MAX].
    Count(usize),
    /// The range of this index is empty or ends before it starts.
    Empty(usize),
    /// The range of this index starts before the end of the one before it.
    Order(usize),
    /// The range of this index ends past the file's final length.
    PastEnd { index: usize, end: u64, len: u64 },
    /// The ranges up to this index hold more bytes than [ANSWER_LEN_MAX].
    Len(usize),
}

impl fmt::Display for RangesRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => write!(f, "a request for no range"),
            Self::Count(n) => write!(f, "{n} ranges in a request, at most {RANGES_MAX}"),
            Self::Empty(i) => write!(f, "range {i} is empty"),
            Self::Order(i) => write!(f, "range {i} starts before the end of the one before it"),
            Self::PastEnd { index, end, len } => {
                write!(
                    f,
                    "range {index} ends at byte {end}, the file at byte {len}"
                )
            }
            Self::Len(_) => write!(f, "ranges of more than {ANSWER_LEN_MAX} in a request"),
        }
    }
}

impl Error for RangesRefused {}

/// Check a request for `ranges` of a file whose first `len` bytes are final, and give the bytes of its answer.
///
/// A home calls it before it makes room for the answer. [crate::Transport::fetch_ranges] is never asked for ranges that
/// it refuses: they are at most [RANGES_MAX], ascending without overlap, none empty, and at most [ANSWER_LEN_MAX] together.
///
/// Decode the request with a limit too: this function sees the ranges only once they are in memory.
pub fn check_ranges(ranges: &[Range<u64>], len: u64) -> Result<u64, RangesRefused> {
    if ranges.is_empty() {
        return Err(RangesRefused::None);
    }
    if ranges.len() > RANGES_MAX {
        return Err(RangesRefused::Count(ranges.len()));
    }
    let mut before = 0;
    let mut bytes: u64 = 0;
    for (index, range) in ranges.iter().enumerate() {
        if range.start >= range.end {
            return Err(RangesRefused::Empty(index));
        }
        if range.start < before {
            return Err(RangesRefused::Order(index));
        }
        if range.end > len {
            return Err(RangesRefused::PastEnd {
                index,
                end: range.end,
                len,
            });
        }
        bytes = bytes.saturating_add(range.end.saturating_sub(range.start));
        if bytes > ANSWER {
            return Err(RangesRefused::Len(index));
        }
        before = range.end;
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::reversed_empty_ranges,
        clippy::single_range_in_vec_init,
        reason = "a request may hold any two numbers, and one range"
    )]
    fn a_request_past_a_limit_is_refused() {
        let ok = |ranges: &[Range<u64>]| check_ranges(ranges, 1 << 40);
        assert_eq!(ok(&[0..10, 10..12, 100..101]), Ok(13));
        assert_eq!(ok(&[7..7 + ANSWER]), Ok(ANSWER));
        assert_eq!(ok(&[]), Err(RangesRefused::None));
        assert_eq!(ok(&[0..10, 9..12]), Err(RangesRefused::Order(1)));
        assert_eq!(ok(&[0..10, 0..10]), Err(RangesRefused::Order(1)));
        assert_eq!(ok(&[20..30, 0..10]), Err(RangesRefused::Order(1)));
        assert_eq!(ok(&[5..5]), Err(RangesRefused::Empty(0)));
        assert_eq!(ok(&[u64::MAX..0]), Err(RangesRefused::Empty(0)));
        assert_eq!(ok(&[0..1, 5..6 + ANSWER]), Err(RangesRefused::Len(1)));
        assert_eq!(
            check_ranges(&[0..10, 20..31], 30),
            Err(RangesRefused::PastEnd {
                index: 1,
                end: 31,
                len: 30
            })
        );
        assert!(check_ranges(&[0..u64::MAX], u64::MAX).is_err());
        let many: Vec<Range<u64>> = (0..=1024).map(|i| i * 2..i * 2 + 1).collect();
        assert_eq!(ok(&many), Err(RangesRefused::Count(1025)));
        assert_eq!(ok(&many[1..]), Ok(1024));
    }
}
