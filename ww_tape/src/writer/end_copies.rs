//! The first copies written where a piece ends.
//!
//! A first copy waits for the next call that writes a run ([near](super::near)). The last call of a piece has none
//! after it, so a close and a cut write the copies due by then, before the index: a piece whose definitions lie before
//! one long chunk holds each of them twice.
//!
//! A close is given no definitions, so each record is read back from the piece and checked against its hash. One that
//! doesn't read has no copy, and neither has a record of a group of puts, which would stand outside its group. What is
//! due follows from the blocks in the piece alone, so a writer resumed after a crash in here writes the rest.

use alloc::collections::BTreeSet;
use alloc::vec;
use alloc::vec::Vec;

use super::near::Single;
use super::{Candidate, Item, PutsEnd, Rule, TapeWriter, WriteError};
use crate::sink::TapeSink;
use crate::state::{ItemHash, Slot};
use crate::{Block, FLAG_GROUP, FromFile, MAX_BLOCK_LEN};
use exact_units::Bytes;

/// Bytes of the items one run of first copies at a piece's end holds, or one longer item: 1 MiB.
///
/// The writer holds them in memory while it writes the run, so they bound what a close takes.
pub const END_COPIES_RUN_MAX: Bytes<u64> = Bytes::new(1 << 20);

impl<S: TapeSink> TapeWriter<S> {
    /// Write the first copies due where the piece ends, in runs of at most [END_COPIES_RUN_MAX], until none is due. A
    /// copy the piece has no room for in its state entries is left out, as in a call. None is written while a
    /// caller's unit is open, whose blocks a copy would part, nor after a close with nothing written since.
    pub(super) fn write_end_copies(&mut self) -> Result<(), WriteError<S::Error>> {
        if self.unit_open || self.append_head.is_some() {
            return Ok(());
        }
        self.load_near();
        let mut tried = BTreeSet::new();
        loop {
            let mut due = self
                .near
                .singles(self.offset(), self.near_policy.copy_first);
            due.retain(|s| !tried.contains(&s.slot) && self.copied(&s.slot));
            if due.is_empty() {
                return Ok(());
            }
            tried.extend(due.iter().map(|s| s.slot));
            self.copy_singles(&due)?;
        }
    }

    /// Whether the policy of `slot`'s track asks for copies.
    fn copied(&self, slot: &Slot) -> bool {
        self.end_rule(slot).is_some_and(|r| r.copies.get() > 0)
    }

    /// How a record in `slot` is put, by the definitions placed in the piece; None for a state track not defined in it.
    fn end_rule(&self, slot: &Slot) -> Option<Rule> {
        match slot {
            Slot::State { track } => self.relations.state_policy(*track).map(|p| self.rule(p)),
            _ => Some(self.definitions_rule()),
        }
    }

    /// Write a copy of each record of `due` that reads, in runs.
    fn copy_singles(&mut self, due: &[Single]) -> Result<(), WriteError<S::Error>> {
        let (mut run, mut bytes) = (Vec::new(), 0u64);
        // records of one block follow each other: it is read once
        for of_block in due.chunk_by(|a, b| a.at == b.at) {
            for c in self.read_singles(of_block) {
                let len = super::wide(c.item.bytes().len());
                if !run.is_empty() && bytes.saturating_add(len) > END_COPIES_RUN_MAX.get() {
                    self.write_run(&run)?;
                    run.clear();
                    bytes = 0;
                }
                bytes = bytes.saturating_add(len);
                run.push(c);
            }
        }
        self.write_run(&run)
    }

    /// Write `cands` as one run, those the piece has room for.
    fn write_run(&mut self, cands: &[Candidate<'_>]) -> Result<(), WriteError<S::Error>> {
        let max = crate::cap_usize(self.indexer.policy().state_entries_max.get());
        let room = max.saturating_sub(self.indexer.states());
        let cands = cands.get(..room).unwrap_or(cands);
        self.write_chosen(cands, &vec![true; cands.len()], PutsEnd::Last)
    }

    /// The records of `due`, all of one block, read back from it. None of a block that doesn't read or is a group's.
    fn read_singles(&self, due: &[Single]) -> Vec<Candidate<'static>> {
        due.first()
            .and_then(|of| self.read_block(of, due))
            .unwrap_or_default()
    }

    /// [Self::read_singles] from the block of `of`; None when it is not to be copied from.
    fn read_block(&self, of: &Single, due: &[Single]) -> Option<Vec<Candidate<'static>>> {
        let len = FromFile::new(of.len).at_most(MAX_BLOCK_LEN).ok()?;
        let mut buf = vec![0u8; len];
        self.sink.read_at(of.at, &mut buf).ok()?;
        let block = Block::read(&buf).ok()?;
        if block.flags & FLAG_GROUP != 0 || !block.kind.holds_records() {
            return None;
        }
        let mut decoded = Vec::new();
        let block = block.decode(&mut decoded).ok()?;
        let mut out: Vec<Candidate<'static>> = Vec::new();
        for r in block.records().flatten() {
            let Some(slot) = Slot::of(r.track, r.item, block.is_keyed()) else {
                continue;
            };
            let hash = ItemHash::of(r.item);
            let is_due = due.iter().any(|s| s.slot == slot && s.hash == hash);
            if !is_due || out.iter().any(|c| c.slot == slot) {
                continue;
            }
            let Some(rule) = self.end_rule(&slot) else {
                continue;
            };
            out.push(Candidate {
                slot,
                rule,
                track: r.track,
                at: r.at,
                item: Item::Owned(r.item.to_vec()),
                hash,
            });
        }
        Some(out)
    }
}
