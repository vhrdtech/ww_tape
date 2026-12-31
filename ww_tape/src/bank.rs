//! What a levels track's definition says of its signals: widths, levels, names and where they stand in a design.
//!
//! A levels track ([TrackKind::Levels](crate::TrackKind::Levels)) holds a **bank**: signals numbered from 0, fixed by
//! the definition. A source that learns of more signals later defines another track. The chunks and their layout are
//! in `levels`.
//!
//! Names are apart from signals, since a design names one signal at many places: a clock passed down through a
//! hundred modules is one signal with a hundred names. Each name stands in a scope, a module or a block, and scopes
//! form a tree.

use shrink_wrap::prelude::*;

/// Most wires of one signal.
pub const SIGNAL_WIDTH_MAX: u32 = 65_535;
/// Most signals of one bank.
pub const BANK_SIGNALS_MAX: usize = 1 << 20;
/// Most wires of a bank's signals together: a frame is at most 8 MiB and a bit per signal.
pub const BANK_WIRES_MAX: usize = 16 << 20;
/// Most names of a bank's signals.
pub const BANK_NAMES_MAX: usize = 4 << 20;
/// Most scopes of a bank, and most lists of names for values.
pub const BANK_SCOPES_MAX: usize = 1 << 20;

/// The signals of a levels track.
#[derive_shrink_wrap(owned(feature = "std"), derive(Debug, PartialEq, Eq, Clone))]
pub struct LevelsDef<'i> {
    /// The signals by number, 1 to [BANK_SIGNALS_MAX].
    pub signals: RefVec<'i, SignalDef<'i>>,
    /// The scopes the names stand in, each after the one around it.
    pub scopes: RefVec<'i, ScopeDef<'i>>,
    /// The names of the signals, any number for each.
    pub names: RefVec<'i, SignalName<'i>>,
    /// Lists of names for values, which signals name by their place ([SignalDef::value_names]).
    pub value_names: RefVec<'i, ValueNames<'i>>,
    /// How much earlier than its tick a change may have happened, in ticks: one sample period where the signals were
    /// sampled, 0 where the times are exact. A change at tick t happened in `(t - early, t]`.
    pub early: u64,
}

/// One signal of a bank.
#[derive_shrink_wrap(owned(feature = "std"), derive(Debug, PartialEq, Eq, Clone))]
pub struct SignalDef<'i> {
    /// Its wires, 1 to [SIGNAL_WIDTH_MAX].
    pub width: UNib32,
    /// The levels a wire of it takes.
    pub levels: SignalLevels,
    /// Its type as the source writes it (`std_logic_vector`, `reg`), empty for none.
    pub type_name: &'i str,
    /// The names of its values: the place in [LevelsDef::value_names] plus 1; 0 for none.
    pub value_names: UNib32,
}

/// The levels a wire takes, each set holding the one before.
#[derive_shrink_wrap(borrowed, owned(feature = "std"), derive(Debug, PartialEq, Eq, Clone, Copy, Hash), ww_repr = u4)]
pub enum SignalLevels {
    /// 0 and 1.
    Two,
    /// 0, 1, Z and X, as in Verilog.
    Four,
    /// The nine of IEEE 1164: 0, 1, Z, X, L, H, W, U and -.
    Nine,
}

/// A scope of a design: a module, a block, a group.
#[derive_shrink_wrap(owned(feature = "std"), derive(Debug, PartialEq, Eq, Clone))]
pub struct ScopeDef<'i> {
    /// The scope around it: its place in [LevelsDef::scopes] plus 1, before this one; 0 for none.
    pub parent: UNib32,
    pub name: &'i str,
    /// What it is, as the source writes it (`module`, `task`), empty for not said.
    pub kind: &'i str,
}

/// A name of a signal.
#[derive_shrink_wrap(owned(feature = "std"), derive(Debug, PartialEq, Eq, Clone))]
pub struct SignalName<'i> {
    /// The signal's number.
    pub signal: UNib32,
    /// The scope it stands in: the place in [LevelsDef::scopes] plus 1; 0 for none.
    pub scope: UNib32,
    pub name: &'i str,
    /// The wires' numbers in the source (`[7:0]`); None: not said.
    pub range: Option<WireRange>,
}

/// The numbers a source gives a signal's outermost wires: `left` that of the highest, `right` that of wire 0.
#[derive_shrink_wrap(
    borrowed,
    owned(feature = "std"),
    derive(Debug, PartialEq, Eq, Clone, Copy, Hash)
)]
pub struct WireRange {
    pub left: i32,
    pub right: i32,
}

/// Names for the values of a signal, a state machine's states.
#[derive_shrink_wrap(owned(feature = "std"), derive(Debug, PartialEq, Eq, Clone))]
pub struct ValueNames<'i> {
    pub names: RefVec<'i, ValueName<'i>>,
}

/// The name of one value.
#[derive_shrink_wrap(owned(feature = "std"), derive(Debug, PartialEq, Eq, Clone))]
pub struct ValueName<'i> {
    /// The levels, the highest wire first, a letter each of `01ZXLHWU-`.
    pub levels: &'i str,
    pub name: &'i str,
}

/// Why a definition's signals make no bank.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BankError {
    /// No signal, or more than [BANK_SIGNALS_MAX].
    Signals,
    /// More than [BANK_WIRES_MAX] wires together.
    Wires,
    /// A signal of no wires or more than [SIGNAL_WIDTH_MAX].
    Width { signal: u32 },
    /// A signal of a set of levels this build doesn't know.
    Levels { signal: u32 },
    /// More than [BANK_NAMES_MAX] names, or more than [BANK_SCOPES_MAX] scopes or lists of names for values.
    Names,
    /// Name, scope or signal `at` names a signal, a scope or a list that isn't there.
    Reference { at: u32 },
    /// The definition's bytes don't read.
    Bytes(shrink_wrap::Error),
    /// The track is state, has relations or items other than [RawBytes](crate::Items::RawBytes).
    Track,
}

impl core::fmt::Display for BankError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Signals => write!(f, "a bank holds 1 to {BANK_SIGNALS_MAX} signals"),
            Self::Wires => write!(f, "a bank holds at most {BANK_WIRES_MAX} wires"),
            Self::Width { signal } => {
                write!(f, "signal {signal} has no wires or over {SIGNAL_WIDTH_MAX}")
            }
            Self::Levels { signal } => {
                write!(f, "signal {signal} takes levels unknown to this build")
            }
            Self::Names => write!(f, "too many names, scopes or lists of value names"),
            Self::Reference { at } => write!(f, "entry {at} names a part that isn't there"),
            Self::Bytes(e) => write!(f, "the bank's definition doesn't read: {e}"),
            Self::Track => write!(
                f,
                "a levels track is a stream of raw bytes without relations"
            ),
        }
    }
}

impl core::error::Error for BankError {}

impl LevelsDef<'_> {
    /// Check the definition: the counts and widths within their caps, each number of a part one that is there.
    ///
    /// Levels unknown to this build pass, as a later version's: the track's chunks are then refused (`BankShape::of`).
    pub fn check(&self) -> Result<(), BankError> {
        let (signals, scopes) = (self.signals.len(), self.scopes.len());
        if signals == 0 || signals > BANK_SIGNALS_MAX {
            return Err(BankError::Signals);
        }
        let lists = self.value_names.len();
        if self.names.len() > BANK_NAMES_MAX || scopes > BANK_SCOPES_MAX || lists > BANK_SCOPES_MAX
        {
            return Err(BankError::Names);
        }
        // `n` counts from 1, 0 for none
        let within = |n: UNib32, len: usize| usize::try_from(n.0).is_ok_and(|n| n <= len);
        let mut wires = 0usize;
        for (at, s) in (0u32..).zip(self.signals.iter()) {
            let s = s.map_err(BankError::Bytes)?;
            if s.width.0 == 0 || s.width.0 > SIGNAL_WIDTH_MAX {
                return Err(BankError::Width { signal: at });
            }
            if !within(s.value_names, lists) {
                return Err(BankError::Reference { at });
            }
            wires = wires.saturating_add(usize::try_from(s.width.0).unwrap_or(usize::MAX));
        }
        if wires > BANK_WIRES_MAX {
            return Err(BankError::Wires);
        }
        for (at, s) in (0u32..).zip(self.scopes.iter()) {
            // counted from 1, so a scope before this one is at most its place
            if s.map_err(BankError::Bytes)?.parent.0 > at {
                return Err(BankError::Reference { at });
            }
        }
        for (at, n) in (0u32..).zip(self.names.iter()) {
            let n = n.map_err(BankError::Bytes)?;
            let signal = usize::try_from(n.signal.0).is_ok_and(|s| s < signals);
            if !signal || !within(n.scope, scopes) {
                return Err(BankError::Reference { at });
            }
        }
        for v in self.value_names.iter() {
            for n in v.map_err(BankError::Bytes)?.names.iter() {
                n.map_err(BankError::Bytes)?;
            }
        }
        Ok(())
    }
}
