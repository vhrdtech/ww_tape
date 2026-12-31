//! What a [TapeWriter](super::TapeWriter) remembers of the state records of the piece it writes: per slot, the newest
//! item, where it lies and how many records of it lie in the piece.
//!
//! - **Near.** A put writes an item unless the newest record of its slot ([Slot]) is the same item (by [ItemHash]) at
//!   most `near` bytes behind ([StatePolicy::near](crate::StatePolicy)). The memory is per slot, not per hash: a slot
//!   that went from item A to B and back to A needs A written again, though A lies close behind.
//! - **Copies on use.** A put of the same item close behind still writes it, as a copy, while fewer than
//!   1 + [StatePolicy::copies](crate::StatePolicy) records of it lie in the piece and the newest lies far enough
//!   behind: [NearPolicy::copy_first] for the first copy, counted from the end of the block holding the record, and
//!   [NearPolicy::copy_spacing] for each one after it.
//! - **First copies swept.** The first copy needs no use. A call that writes a run first writes the first copy of
//!   each definition and plain state item the block of whose one record ends [NearPolicy::copy_first] behind
//!   ([Near::first_copies]): a quiet track's carried definition gets it too. A keyed record is copied on use only. Where the piece ends, by a close or a cut, those due then are
//!   written before its index (`super::end_copies`).
//! - **Twice at once.** A definition a track asks to have written twice
//!   ([TrackDef::defined_twice](crate::TrackDef::defined_twice)) is written while fewer than two records of it lie in
//!   the piece. Its first record gets a copy after its run ([FLAG_TWICE](crate::FLAG_TWICE)); one written once before (a clock a track
//!   that asked nothing put) is written once more. Its copies spaced apart come on top of those two.
//! - **Cap.** The memory holds at most [NearPolicy::memory_max] slots and forgets the one written longest ago first;
//!   a slot forgotten costs one more write, never a wrong read. The layout and the producer, two slots every call
//!   uses, are held besides and never forgotten. A slot whose newest record lies in a damaged block
//!   (a resume knows it from the index) is held as unknown: the next put writes.
//! - **Before a close.** A writer going on after a close knows the definitions before it from the index
//!   (`Before`), read at its first put. A put relies on one only once its block was read back and holds the item:
//!   one that doesn't is written again. Such a record gets a copy on use or where the piece ends.
//!
//! Everything here follows from the blocks written, in order (the writer learns every state record of every block, a
//! resume's replay included), so a resumed writer decides as the writer did before the crash. A relay that hands
//! blocks to several consumers ([Near] per consumer, positions in that consumer's stream) decides by the same rule.

use alloc::collections::{BTreeMap, BTreeSet};
use core::ops::Range;

use crate::state::{ItemHash, Slot};
use exact_units::units::Item;
use exact_units::{Bytes, Count};

/// Bytes between records of an item before a use writes a copy after the first ([NearPolicy::copy_spacing]): 1 MiB,
/// past the damage around one place (a block or two).
pub const COPY_SPACING: Bytes<u64> = Bytes::new(1 << 20);
/// Bytes from an item's first record in a piece to its first copy ([NearPolicy::copy_first]): 4 KiB.
///
/// That is one sector of a disk or card. They count from the end of the block holding the record, so any one sector lost
/// leaves a record of each definition, however long it is.
pub const COPY_FIRST: Bytes<u64> = Bytes::new(4 << 10);
/// Slots a writer remembers by default ([NearPolicy::memory_max]).
pub const MEMORY_MAX: Count<Item, u64> = Count::new(1 << 18);

/// How a [TapeWriter](super::TapeWriter) remembers and copies state records, see the [module docs](self). Changed
/// while writing with [TapeWriter::set_near_policy](super::TapeWriter::set_near_policy); a resume is to be given the
/// policy the piece was written with.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct NearPolicy {
    /// Bytes from the end of the block holding the first record of an item to where its first copy is written
    /// ([COPY_FIRST]): no stretch of as many bytes holds parts of both.
    pub copy_first: Bytes<u64>,
    /// Bytes from the newest record of an item to where a use writes each copy after the first ([COPY_SPACING]).
    pub copy_spacing: Bytes<u64>,
    /// Slots remembered ([MEMORY_MAX]).
    pub memory_max: Count<Item, u64>,
    /// Bytes of the newest state items kept for a cut to carry ([KEPT_BYTES_MAX](super::KEPT_BYTES_MAX)).
    pub kept_bytes_max: Bytes<u64>,
}

impl Default for NearPolicy {
    fn default() -> Self {
        Self {
            copy_first: COPY_FIRST,
            copy_spacing: COPY_SPACING,
            memory_max: MEMORY_MAX,
            kept_bytes_max: super::KEPT_BYTES_MAX,
        }
    }
}

/// The newest record of a slot in the piece.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Written {
    /// None when the block holding it is damaged: the item isn't known
    hash: Option<ItemHash>,
    /// Where the block holding it starts in the piece
    at: u64,
    /// Where that block ends
    end: u64,
    /// Records of this item in the slot in the piece, the newest included
    records: u32,
}

/// What a put decides by: the slot's `near`, the copies its track asks for and the spacing between them.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    /// Bytes behind a use within which the newest record of the item serves ([StatePolicy::near](crate::StatePolicy)).
    pub near: Bytes<u32>,
    /// Copies after the first record ([StatePolicy::copies](crate::StatePolicy)).
    pub copies: Count<Item, u8>,
    /// Bytes from the end of the first record's block to where the first copy is written ([NearPolicy::copy_first]).
    pub first: Bytes<u64>,
    /// Bytes from the newest record to where a use writes each copy after the first ([NearPolicy::copy_spacing]).
    pub spacing: Bytes<u64>,
    /// Whether the record is written twice at once ([TrackDef::defined_twice](crate::TrackDef::defined_twice)).
    pub twice: bool,
}

/// The newest record of a slot before the close a writer goes on after, as the piece's index lists it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Before {
    pub(crate) hash: ItemHash,
    /// Where the block holding it starts in the piece
    pub(crate) at: u64,
    /// Bytes of that block
    pub(crate) len: u32,
    /// Records of this item in the slot, the newest included
    pub(crate) records: u32,
}

impl Before {
    fn written(&self) -> Written {
        Written {
            hash: Some(self.hash),
            at: self.at,
            end: self.at.saturating_add(u64::from(self.len)),
            records: self.records,
        }
    }
}

/// A record that is the only one of its item in its slot ([Near::singles]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Single {
    pub(crate) slot: Slot,
    pub(crate) hash: ItemHash,
    /// Where the block holding it starts in the piece
    pub(crate) at: u64,
    /// Bytes of that block
    pub(crate) len: u32,
}

/// The state records of a piece a writer remembers, see the [module docs](self).
#[derive(Clone, Debug, Default)]
pub struct Near {
    /// The records before the close in force no put has relied on yet, their blocks not read back
    before: BTreeMap<Slot, Before>,
    slots: BTreeMap<Slot, Written>,
    /// The slots remembered by where their newest record lies, oldest first
    by_age: BTreeSet<(u64, Slot)>,
    /// The slots of definitions and plain state items of at most two records, by where the newest's block ends: those whose
    /// first copy may be due ([Self::first_copies])
    unswept: BTreeSet<(u64, Slot)>,
}

/// Whether a record in `slot` gets its first copy without a use: a definition a writer holds, or a plain state item.
fn swept(slot: &Slot) -> bool {
    match slot {
        Slot::Keyed { .. } => false,
        Slot::Own { kind, .. } => matches!(
            kind,
            crate::DefinitionKind::Bundle | crate::DefinitionKind::Schema
        ),
        _ => true,
    }
}

impl Near {
    /// Forget everything: a new piece has nothing behind it.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Hold `before`, the records of the slots before the close the writer goes on after, the newest `policy` keeps.
    pub(crate) fn hold_before(&mut self, before: BTreeMap<Slot, Before>, policy: &NearPolicy) {
        self.before = before;
        let max = crate::cap_usize(policy.memory_max.get()).max(1);
        let over = self.before.len().saturating_sub(max);
        if over > 0 {
            let mut ages: alloc::vec::Vec<_> =
                self.before.iter().map(|(s, b)| (b.at, *s)).collect();
            ages.sort_unstable();
            for (_, slot) in ages.into_iter().take(over) {
                self.before.remove(&slot);
            }
        }
    }

    /// The record of the item `hash` in `slot` before the close, when no put relied on it yet.
    pub(crate) fn before(&self, slot: &Slot, hash: ItemHash) -> Option<Before> {
        self.before.get(slot).filter(|b| b.hash == hash).copied()
    }

    /// The block at `at`, before the close, was read back and holds the records `held`: the slots whose newest
    /// record it holds are remembered, the others the index places there forgotten.
    pub(crate) fn read_back(&mut self, at: u64, held: &[(Slot, ItemHash)], policy: &NearPolicy) {
        let there: alloc::vec::Vec<_> = self
            .before
            .iter()
            .filter(|(_, b)| b.at == at)
            .map(|(s, b)| (*s, *b))
            .collect();
        for (slot, b) in there {
            self.before.remove(&slot);
            if held.contains(&(slot, b.hash)) {
                self.remember(slot, b.written(), false, policy);
            }
        }
    }

    /// Whether a put of the item `hash` in `slot` writes it, the call's blocks of puts taking the bytes `puts` of the
    /// piece: not when the slot's newest record is that item at most `rule.near` behind their end, unless it is due a
    /// copy.
    ///
    /// A copy is due by where they start: it may lie there, however long the items put with it are.
    pub fn writes(&self, slot: &Slot, hash: ItemHash, puts: Range<u64>, rule: Rule) -> bool {
        self.writes_new(slot, hash, puts.end, rule)
            || self
                .slots
                .get(slot)
                .is_some_and(|w| Self::copy(w, puts.start, rule))
    }

    /// [Self::writes] but never for a copy spaced apart: the item written only where it isn't the newest record of
    /// its slot within `rule.near`, or where it is to be written twice at once.
    pub fn writes_new(&self, slot: &Slot, hash: ItemHash, pos: u64, rule: Rule) -> bool {
        let Some(w) = self.slots.get(slot) else {
            return true;
        };
        let behind = pos.saturating_sub(w.at);
        w.hash != Some(hash) || behind > u64::from(rule.near.get()) || (rule.twice && w.records < 2)
    }

    /// Whether a copy of `w`'s item is due at `pos`: fewer records than the copies `rule` asks, and the first copy
    /// [Rule::first] past the end of its block, each later one [Rule::spacing] past its start.
    fn copy(w: &Written, pos: u64, rule: Rule) -> bool {
        let twice = u32::from(rule.twice);
        let copies = u32::from(rule.copies.get()).saturating_add(twice);
        let spaced = w.records.saturating_sub(twice.saturating_add(1));
        let (from, spacing) = if spaced == 0 {
            (w.end, rule.first)
        } else {
            (w.at, rule.spacing)
        };
        w.records <= copies && from.saturating_add(spacing.get()) <= pos
    }

    /// The slots whose newest record's block ends at least `first` bytes behind `pos` that may be due their first copy, the
    /// oldest first, into `out` (cleared first). [Self::first_copy_due] decides each.
    pub fn first_copies(&self, pos: u64, first: Bytes<u64>, out: &mut alloc::vec::Vec<Slot>) {
        out.clear();
        out.extend(self.first_copies_iter(pos, first));
    }

    /// [Self::first_copies] as an iterator, allocating nothing: the oldest first, and none past the first slot not
    /// yet `first` bytes behind `pos`.
    pub fn first_copies_iter(
        &self,
        pos: u64,
        first: Bytes<u64>,
    ) -> impl Iterator<Item = Slot> + '_ {
        self.unswept
            .iter()
            .take_while(move |(end, _)| end.saturating_add(first.get()) <= pos)
            .map(|(_, s)| *s)
    }

    /// The definitions and plain state items of one record in the piece, still the newest of its slot, whose block ends
    /// at least `first` bytes behind `pos`, by where they lie: those a piece that ends at `pos` copies. Those before
    /// the close the writer goes on after are among them, and records of groups.
    pub(crate) fn singles(&self, pos: u64, first: Bytes<u64>) -> alloc::vec::Vec<Single> {
        let before = self.before.iter().map(|(s, b)| (s, b.written()));
        let mut out: alloc::vec::Vec<Single> = self
            .slots
            .iter()
            .map(|(s, w)| (s, *w))
            .chain(before)
            .filter(|(s, w)| w.records == 1 && swept(s) && w.end.saturating_add(first.get()) <= pos)
            .filter_map(|(slot, w)| {
                Some(Single {
                    slot: *slot,
                    hash: w.hash?,
                    at: w.at,
                    len: u32::try_from(w.end.saturating_sub(w.at)).ok()?,
                })
            })
            .collect();
        out.sort_unstable_by_key(|s| (s.at, s.slot));
        out
    }

    /// Whether the record of item `hash` in `slot` is due its first copy at `pos` under `rule`: Some(true) when it
    /// is, Some(false) when the slot is past its first copy (it leaves [Self::first_copies]), None when the slot's
    /// newest record is another item or not known.
    pub fn first_copy_due(
        &mut self,
        slot: &Slot,
        hash: ItemHash,
        pos: u64,
        rule: Rule,
    ) -> Option<bool> {
        let due = self.first_copy_check(slot, hash, pos, rule);
        if due == Some(false) {
            self.swept(slot);
        }
        due
    }

    /// [Self::first_copy_due] that leaves [Self::first_copies] as it is: Some(false) for a slot past its first
    /// copy, which [Self::swept] takes out.
    pub fn first_copy_check(
        &self,
        slot: &Slot,
        hash: ItemHash,
        pos: u64,
        rule: Rule,
    ) -> Option<bool> {
        let w = self.slots.get(slot)?;
        if w.hash != Some(hash) {
            return None;
        }
        let twice = u32::from(rule.twice);
        let first = w.records <= twice.saturating_add(1) && rule.copies.get() > 0;
        if !first {
            return Some(false);
        }
        Some(Self::copy(w, pos, rule))
    }

    /// Take `slot`, past its first copy, out of [Self::first_copies].
    pub fn swept(&mut self, slot: &Slot) {
        if let Some(w) = self.slots.get(slot) {
            let end = w.end;
            self.unswept.remove(&(end, *slot));
        }
    }

    /// Note a record of item `hash` in `slot` written in the block that takes the bytes `block` of the piece (None: the
    /// block is damaged and the item unknown); `policy` caps the memory.
    pub fn wrote(
        &mut self,
        slot: Slot,
        hash: Option<ItemHash>,
        block: Range<u64>,
        policy: &NearPolicy,
    ) {
        let before = self.before.remove(&slot).map(|b| b.written());
        let records = match self.slots.get(&slot).copied().or(before) {
            Some(o) if hash.is_some() && o.hash == hash => o.records.saturating_add(1),
            _ => 1,
        };
        let written = Written {
            hash,
            at: block.start,
            end: block.end,
            records,
        };
        let sweep = hash.is_some() && records <= 2 && swept(&slot);
        self.remember(slot, written, sweep, policy);
    }

    /// Hold `written` as the newest record of `slot`, due its first copy without a use when `sweep`; `policy` caps
    /// the memory.
    fn remember(&mut self, slot: Slot, written: Written, sweep: bool, policy: &NearPolicy) {
        let Written { at, end, .. } = written;
        let old = self.slots.insert(slot, written);
        if let Some(o) = old {
            self.by_age.remove(&(o.at, slot));
            self.unswept.remove(&(o.end, slot));
        }
        if !matches!(slot, Slot::Layout | Slot::Producer) {
            self.by_age.insert((at, slot));
        }
        if sweep {
            self.unswept.insert((end, slot));
        }
        while self.by_age.len() > crate::cap_usize(policy.memory_max.get()).max(1) {
            let Some((_, oldest)) = self.by_age.pop_first() else {
                break;
            };
            if let Some(w) = self.slots.remove(&oldest) {
                self.unswept.remove(&(w.end, oldest));
            }
        }
    }

    /// [Self::wrote] for a record of a group of puts: it gets no first copy without a use, which would stand
    /// outside its group and outlive a damaged group's drop.
    pub fn wrote_in_group(
        &mut self,
        slot: Slot,
        hash: ItemHash,
        block: Range<u64>,
        policy: &NearPolicy,
    ) {
        let end = block.end;
        self.wrote(slot, Some(hash), block, policy);
        self.unswept.remove(&(end, slot));
    }

    /// Records of the item `hash` in `slot` the piece holds, the newest of the slot among them; 0 when the slot's
    /// newest record is another item, unknown, or not remembered.
    pub fn records_of(&self, slot: &Slot, hash: ItemHash) -> u32 {
        self.slots
            .get(slot)
            .filter(|w| w.hash == Some(hash))
            .map_or(0, |w| w.records)
    }

    /// Slots remembered.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether no slot is remembered.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackNum;

    const RULE: Rule = Rule {
        near: Bytes::new(1000),
        copies: Count::new(0),
        first: Bytes::new(10),
        spacing: Bytes::new(10),
        twice: false,
    };

    /// A record in a block at `offset`, its length left out of account.
    fn wrote(n: &mut Near, slot: Slot, item: &[u8], offset: u64, p: &NearPolicy) {
        n.wrote(slot, Some(ItemHash::of(item)), offset..offset, p);
    }

    /// The first copy counts from the end of the block that holds the first record, later ones from the start.
    #[test]
    fn the_first_copy_counts_from_the_end_of_the_block() {
        let p = NearPolicy::default();
        let rule = Rule {
            copies: Count::new(2),
            first: Bytes::new(4),
            spacing: Bytes::new(10),
            ..RULE
        };
        let s = Slot::Clock {
            number: crate::ClockNum::new(1),
        };
        let a = ItemHash::of(b"A");
        let mut n = Near::default();
        n.wrote(s, Some(a), 0..60, &p);
        let mut out = alloc::vec::Vec::new();
        n.first_copies(63, rule.first, &mut out);
        assert!(
            out.is_empty() && !n.writes(&s, a, 63..63, rule),
            "3 bytes past the block"
        );
        n.first_copies(64, rule.first, &mut out);
        assert_eq!(out, [s]);
        assert_eq!(n.first_copy_due(&s, a, 64, rule), Some(true));
        assert!(n.writes(&s, a, 64..64, rule));
        n.wrote(s, Some(a), 64..124, &p);
        assert_eq!(n.first_copy_due(&s, a, 200, rule), Some(false));
        n.first_copies(1 << 20, rule.first, &mut out);
        assert!(out.is_empty(), "swept once");
        assert!(!n.writes(&s, a, 73..73, rule) && n.writes(&s, a, 74..74, rule));
    }

    #[test]
    fn a_slot_that_moved_on_and_back_is_written_again() {
        let p = NearPolicy::default();
        let mut n = Near::default();
        let s = Slot::State {
            track: TrackNum::new(3),
        };
        wrote(&mut n, s, b"A", 0, &p);
        assert!(!n.writes(&s, ItemHash::of(b"A"), 100..100, RULE));
        wrote(&mut n, s, b"B", 100, &p);
        assert!(n.writes(&s, ItemHash::of(b"A"), 200..200, RULE));
        assert!(n.writes(&s, ItemHash::of(b"B"), 2000..2000, RULE));
    }

    #[test]
    fn a_use_writes_the_copies_spaced() {
        let p = NearPolicy::default();
        let rule = Rule {
            copies: Count::new(2),
            ..RULE
        };
        let mut n = Near::default();
        let s = Slot::Track {
            number: TrackNum::new(1),
        };
        let a = ItemHash::of(b"A");
        wrote(&mut n, s, b"A", 0, &p);
        assert!(!n.writes(&s, a, 9..9, rule));
        assert!(n.writes(&s, a, 10..10, rule));
        wrote(&mut n, s, b"A", 10, &p);
        assert!(!n.writes(&s, a, 19..19, rule));
        assert!(n.writes(&s, a, 20..20, rule));
        wrote(&mut n, s, b"A", 20, &p);
        // three records lie in the piece: no more copies, only past near
        assert!(!n.writes(&s, a, 500..500, rule));
        assert!(n.writes(&s, a, 1021..1021, rule));
    }

    #[test]
    fn the_first_copy_comes_at_copy_first_and_later_ones_spaced() {
        let p = NearPolicy::default();
        let rule = Rule {
            copies: Count::new(2),
            first: Bytes::new(4),
            spacing: Bytes::new(10),
            ..RULE
        };
        let mut n = Near::default();
        let s = Slot::Producer;
        let a = ItemHash::of(b"A");
        wrote(&mut n, s, b"A", 0, &p);
        assert!(!n.writes(&s, a, 3..3, rule));
        assert!(n.writes(&s, a, 4..4, rule));
        wrote(&mut n, s, b"A", 4, &p);
        assert!(!n.writes(&s, a, 13..13, rule));
        assert!(n.writes(&s, a, 14..14, rule));
    }

    #[test]
    fn a_single_record_is_swept_once_copy_first_lies_behind() {
        let p = NearPolicy::default();
        let rule = Rule {
            copies: Count::new(2),
            first: Bytes::new(4),
            ..RULE
        };
        let mut n = Near::default();
        let t = Slot::Track {
            number: TrackNum::new(1),
        };
        let k = Slot::Keyed {
            track: TrackNum::new(2),
            key: crate::KeyId::of(b"k").unwrap(),
        };
        let g = Slot::State {
            track: TrackNum::new(3),
        };
        wrote(&mut n, t, b"A", 0, &p);
        wrote(&mut n, k, b"K", 0, &p);
        n.wrote_in_group(g, ItemHash::of(b"G"), 0..0, &p);
        let mut out = alloc::vec::Vec::new();
        n.first_copies(3, Bytes::new(4), &mut out);
        assert!(out.is_empty(), "not yet 4 bytes behind");
        // the keyed record and the group's record are copied on use only
        n.first_copies(4, Bytes::new(4), &mut out);
        assert_eq!(out, [t]);
        let a = ItemHash::of(b"A");
        assert_eq!(n.first_copy_due(&t, a, 4, rule), Some(true));
        assert_eq!(n.first_copy_due(&t, ItemHash::of(b"B"), 4, rule), None);
        // once copied, the slot is past its first copy and leaves the sweep
        wrote(&mut n, t, b"A", 4, &p);
        n.first_copies(100, Bytes::new(4), &mut out);
        assert_eq!(out, [t]);
        assert_eq!(n.first_copy_due(&t, a, 100, rule), Some(false));
        n.first_copies(100, Bytes::new(4), &mut out);
        assert_eq!(
            out,
            [] as [crate::state::Slot; 0],
            "the copied slot is not due again"
        );
    }

    #[test]
    fn a_record_written_twice_keeps_its_spaced_copies() {
        let p = NearPolicy::default();
        let rule = Rule {
            copies: Count::new(1),
            twice: true,
            ..RULE
        };
        let mut n = Near::default();
        let s = Slot::Clock {
            number: crate::ClockNum::new(1),
        };
        let a = ItemHash::of(b"A");
        // one record, written by a put of a track that doesn't ask for it twice: the next put writes it again
        wrote(&mut n, s, b"A", 0, &p);
        assert!(n.writes(&s, a, 1..1, rule));
        wrote(&mut n, s, b"A", 1, &p);
        assert!(!n.writes(&s, a, 10..10, rule));
        // the two at once, then one copy spaced apart
        assert!(n.writes(&s, a, 11..11, rule));
        wrote(&mut n, s, b"A", 11, &p);
        assert!(!n.writes(&s, a, 500..500, rule));
    }

    #[test]
    fn a_damaged_record_is_written_again() {
        let p = NearPolicy::default();
        let mut n = Near::default();
        let s = Slot::State {
            track: TrackNum::new(3),
        };
        wrote(&mut n, s, b"A", 0, &p);
        n.wrote(s, None, 50..60, &p);
        assert!(n.writes(&s, ItemHash::of(b"A"), 60..60, RULE));
    }

    #[test]
    fn the_memory_forgets_the_oldest_first() {
        let p = NearPolicy {
            memory_max: Count::new(2),
            ..NearPolicy::default()
        };
        let mut n = Near::default();
        for (i, t) in [1u32, 2, 3].into_iter().enumerate() {
            wrote(
                &mut n,
                Slot::State {
                    track: TrackNum::new(t),
                },
                b"x",
                i as u64,
                &p,
            );
        }
        assert_eq!(n.len(), 2);
        assert!(n.writes(
            &Slot::State {
                track: TrackNum::new(1)
            },
            ItemHash::of(b"x"),
            3..3,
            RULE
        ));
        assert!(!n.writes(
            &Slot::State {
                track: TrackNum::new(3)
            },
            ItemHash::of(b"x"),
            3..3,
            RULE
        ));
    }
}
