//! The changes of digital signals of two, four or nine levels: one signal's changes in stretches, each a run of
//! ticks and the levels taken at them.
//!
//! A signal is 1 to [SIGNAL_WIDTH_MAX] wires. The level of a wire is four bits, one in each of four **planes**:
//!
//! | Level | value | other | weak | special | code |
//! |---|---|---|---|---|---|
//! | 0 | 0 | 0 | 0 | 0 | 0 |
//! | 1 | 1 | 0 | 0 | 0 | 1 |
//! | Z | 0 | 1 | 0 | 0 | 2 |
//! | X | 1 | 1 | 0 | 0 | 3 |
//! | L | 0 | 0 | 1 | 0 | 4 |
//! | H | 1 | 0 | 1 | 0 | 5 |
//! | W | 1 | 1 | 1 | 0 | 7 |
//! | U | 1 | 1 | 0 | 1 | 11 |
//! | - | 1 | 1 | 1 | 1 | 15 |
//!
//! The other seven codes are damage. The planes `value` and `other` alone read L as 0, H as 1 and W, U and - as X.
//! A plane of a signal of `width` wires is `width.div_ceil(64)` words, wire 0 in bit 0 of the first ([Planes]).
//!
//! A **stretch** ([stretch]) is coded alone: its directory entry gives the changes, the first and the last tick, its
//! own bytes the rest. So identical stretches of two signals have identical bytes.

pub mod stretch;
#[cfg(test)]
mod tests;
mod ticks;
mod values;

pub use stretch::{Stretch, StretchBuf, StretchEncoder};

/// Most wires of one signal.
pub const SIGNAL_WIDTH_MAX: u32 = 65_535;
/// Most changes of one stretch.
pub const STRETCH_CHANGES_MAX: usize = 4096;
/// Most bits one plane of a stretch holds, changes times wires (512 KiB): a stretch of a wide signal ends earlier.
pub const STRETCH_BITS_MAX: usize = 4 << 20;
const _: () = assert!(
    STRETCH_BITS_MAX >= 65_535,
    "a stretch holds a change of the widest signal"
);

/// The wires of a signal: 1 to [SIGNAL_WIDTH_MAX].
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SignalWidth(u16);

impl SignalWidth {
    /// One wire.
    pub const ONE: Self = Self(1);

    /// `wires` as a width; None for 0 and past [SIGNAL_WIDTH_MAX].
    pub fn new(wires: u32) -> Option<Self> {
        u16::try_from(wires).ok().filter(|w| *w != 0).map(Self)
    }

    /// The wires as the number stored.
    pub const fn get(self) -> u16 {
        self.0
    }

    /// The wires.
    pub fn wires(self) -> usize {
        usize::from(self.0)
    }

    /// Words of one plane of one level: at most 1024.
    pub fn words(self) -> usize {
        self.wires().div_ceil(64)
    }

    /// Bytes that hold one plane of one level: at most 8192.
    pub fn bytes(self) -> usize {
        self.wires().div_ceil(8)
    }

    /// The wires in the last word of a plane.
    pub fn last_mask(self) -> u64 {
        match self.wires() % 64 {
            0 => u64::MAX,
            n => (1u64 << n).wrapping_sub(1),
        }
    }

    /// The most changes a stretch of this signal holds: [STRETCH_CHANGES_MAX], fewer where they pass
    /// [STRETCH_BITS_MAX]; 1 and up.
    pub fn stretch_changes_max(self) -> usize {
        STRETCH_BITS_MAX
            .checked_div(self.wires())
            .unwrap_or(1)
            .clamp(1, STRETCH_CHANGES_MAX)
    }
}

/// The levels a wire of a signal may take.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Alphabet {
    /// 0 and 1.
    Two,
    /// 0, 1, Z and X.
    Four,
    /// 0, 1, Z, X, L, H, W, U and -.
    Nine,
}

impl Alphabet {
    /// The levels.
    pub const fn levels(self) -> LevelSet {
        match self {
            Self::Two => LevelSet::TWO,
            Self::Four => LevelSet::FOUR,
            Self::Nine => LevelSet::NINE,
        }
    }

    /// How many levels they are.
    pub const fn count(self) -> u8 {
        match self {
            Self::Two => 2,
            Self::Four => 4,
            Self::Nine => 9,
        }
    }

    /// The planes they need: value, value and other, or all four.
    pub const fn planes(self) -> usize {
        match self {
            Self::Two => 1,
            Self::Four => 2,
            Self::Nine => 4,
        }
    }
}

/// The planes `weak` and `special` of levels: L, H, W, U and -.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Strength<'a> {
    pub weak: &'a [u64],
    pub special: &'a [u64],
}

/// Levels of one signal, one after another, as planes of words.
///
/// Each level takes [SignalWidth::words] words of each plane, wire 0 in bit 0 of the first; bits past the width are 0.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Planes<'a> {
    pub value: &'a [u64],
    /// None: only 0 and 1 (and with [Self::strength] L and H) in these levels.
    pub other: Option<&'a [u64]>,
    /// None: no L, H, W, U or - in these levels.
    pub strength: Option<Strength<'a>>,
}

impl<'a> Planes<'a> {
    /// Levels of 0 and 1 alone.
    pub fn of_value(value: &'a [u64]) -> Self {
        Self {
            value,
            other: None,
            strength: None,
        }
    }

    /// The four planes by number: value, other, weak, special.
    pub fn by_number(self) -> [Option<&'a [u64]>; 4] {
        [
            Some(self.value),
            self.other,
            self.strength.map(|s| s.weak),
            self.strength.map(|s| s.special),
        ]
    }

    /// `n` levels of `words` words from level `first`; None past the end.
    pub fn part(self, first: usize, n: usize, words: usize) -> Option<Self> {
        let from = first.checked_mul(words)?;
        let to = n.checked_mul(words)?.checked_add(from)?;
        Some(Self {
            value: self.value.get(from..to)?,
            other: match self.other {
                Some(p) => Some(p.get(from..to)?),
                None => None,
            },
            strength: match self.strength {
                Some(s) => Some(Strength {
                    weak: s.weak.get(from..to)?,
                    special: s.special.get(from..to)?,
                }),
                None => None,
            },
        })
    }

    /// The levels on any wire of any of these levels of a signal of `width`; an error for planes of another length, a
    /// bit past the width or a code that is no level.
    pub fn check(self, width: SignalWidth) -> Result<LevelSet, LevelsError> {
        let words = width.words();
        let len = self.value.len();
        let same = self.by_number().iter().flatten().all(|p| p.len() == len);
        if !same || !len.is_multiple_of(words) {
            return Err(LevelsError::PlaneLength);
        }
        let mut set = LevelSet::EMPTY;
        let last = words.saturating_sub(1);
        let zero = |p: Option<&[u64]>, i: usize| p.and_then(|p| p.get(i).copied()).unwrap_or(0);
        for (i, v) in self.value.iter().enumerate() {
            let mask = if i.checked_rem(words) == Some(last) {
                width.last_mask()
            } else {
                u64::MAX
            };
            let word = [
                *v,
                zero(self.other, i),
                zero(self.strength.map(|s| s.weak), i),
                zero(self.strength.map(|s| s.special), i),
            ];
            set = set.with_word(word, mask)?;
        }
        Ok(set)
    }
}

/// Why levels are none a signal takes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LevelsError {
    /// The planes are not one length, or not whole levels of the signal's width.
    PlaneLength,
    /// A bit past the signal's width is set.
    PastWidth,
    /// A wire holds a code that is no level.
    NoLevel,
}

impl core::fmt::Display for LevelsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::PlaneLength => "planes of other lengths than the signal's levels take",
            Self::PastWidth => "a bit past the signal's width",
            Self::NoLevel => "a code that is no level",
        })
    }
}

impl core::error::Error for LevelsError {}

/// A set of levels: bit `c` for the level of code `c`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct LevelSet(u16);

impl LevelSet {
    /// No level.
    pub const EMPTY: Self = Self(0);
    /// 0 and 1.
    pub const TWO: Self = Self(0b11);
    /// 0, 1, Z and X.
    pub const FOUR: Self = Self(0b1111);
    /// All nine levels.
    pub const NINE: Self = Self(0b1000_1000_1011_1111);

    /// The set of bits `bits`; None when one is of a code that is no level.
    pub const fn from_bits(bits: u16) -> Option<Self> {
        if bits & !Self::NINE.0 == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// Bit `c` for the level of code `c`.
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// The levels in either set.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether every level of this set is in `other`.
    pub const fn is_within(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    /// The set with the levels of 64 wires, `word` their four planes, the wires in `mask` real ones.
    fn with_word(self, word: [u64; 4], mask: u64) -> Result<Self, LevelsError> {
        let [value, other, weak, special] = word;
        if (value | other | weak | special) & !mask != 0 {
            return Err(LevelsError::PastWidth);
        }
        if other | weak | special == 0 {
            let zero = u16::from(value != mask);
            let one = u16::from(value != 0) << 1;
            return Ok(Self(self.0 | zero | one));
        }
        if (weak & other & !value) | (special & !(value & other)) != 0 {
            return Err(LevelsError::NoLevel);
        }
        let mut bits = self.0;
        for code in 0..16u16 {
            let pick = |plane: u64, bit: u16| if code >> bit & 1 == 1 { plane } else { !plane };
            let wires = pick(value, 0) & pick(other, 1) & pick(weak, 2) & pick(special, 3) & mask;
            bits |= u16::from(wires != 0) << code;
        }
        Ok(Self(bits))
    }
}
