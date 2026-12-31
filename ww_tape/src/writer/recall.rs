//! What a writer going on after a close knows of the definitions before it: a definition the piece holds close
//! behind is not written again ([near](super::near)).
//!
//! The close's index lists each record of a definition: its slot, item hash and block. The writer reads those lists
//! once, at its first put, or before it replays blocks written after the close, so it decides alike with and without
//! a crash in between. A put relies on a record only after its block was read back and holds the item, so a
//! definition damaged since is written again. Where the index doesn't read and its blocks are not all
//! found without it, only the layout and the producer read after the piece head are known.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Range;

use super::near::Before;
use super::{Candidate, TapeWriter, resume};
use crate::index::IndexEntry;
use crate::sink::TapeSink;
use crate::state::{ItemHash, Slot};
use crate::{Block, FromFile, MAX_BLOCK_LEN};

/// The definitions before a close, not read yet.
#[derive(Clone, Debug)]
pub(super) struct Unread {
    /// Where the close record in force starts in the piece
    pub(super) close_at: u64,
    /// The layout and the producer read after the piece head, by slot: their hash and the bytes of their block
    pub(super) head: BTreeMap<Slot, (ItemHash, Range<u64>)>,
}

impl<S: TapeSink> TapeWriter<S> {
    /// Know the definitions among `cands` that lie before the close the writer goes on after, before it decides
    /// which to write.
    pub(super) fn recall(&mut self, cands: &[Candidate<'_>]) {
        self.load_near();
        for c in cands {
            if let Some(b) = self.near.before(&c.slot, c.hash) {
                let held = self.records_at(b).unwrap_or_default();
                self.near.read_back(b.at, &held, &self.near_policy);
            }
        }
    }

    /// Read where the definitions before the close lie, once.
    pub(super) fn load_near(&mut self) {
        let Some(unread) = self.near_unread.take() else {
            return;
        };
        let src = resume::SinkSource(&self.sink);
        // a list with blocks missing may lack a definition's newest record: it is as one that doesn't read
        let listed = crate::TapeReader::open(&src).and_then(|r| {
            let listed = r.definition_entries(0)?;
            Ok((!r.misses_blocks(0, unread.close_at)?).then_some(listed))
        });
        match listed {
            Ok(Some(listed)) => {
                let before = newest(&listed, unread.close_at);
                self.near.hold_before(before, &self.near_policy);
            }
            Ok(None) | Err(_) => {
                for (slot, (hash, at)) in unread.head {
                    self.near.wrote(slot, Some(hash), at, &self.near_policy);
                }
            }
        }
    }

    /// The state records the block of `b` holds, read back; None when it isn't good.
    fn records_at(&self, b: Before) -> Option<Vec<(Slot, ItemHash)>> {
        let len = FromFile::new(b.len).at_most(MAX_BLOCK_LEN).ok()?;
        let mut buf = alloc::vec![0u8; len];
        self.sink.read_at(b.at, &mut buf).ok()?;
        let block = Block::read(&buf).ok()?;
        let entries = IndexEntry::all_of_block(b.at, &block);
        Some(
            entries
                .iter()
                .filter_map(IndexEntry::state)
                .map(|s| (s.slot, s.hash))
                .collect(),
        )
    }
}

/// The newest record of each slot among `listed`, a piece's definitions in file order, that lies before `close_at`.
fn newest(listed: &[IndexEntry], close_at: u64) -> BTreeMap<Slot, Before> {
    let mut out: BTreeMap<Slot, Before> = BTreeMap::new();
    for e in listed.iter().filter(|e| e.offset < close_at) {
        let Some(s) = e.state().filter(|s| s.slot.is_definition()) else {
            continue;
        };
        let records = match out.get(&s.slot) {
            Some(o) if o.hash == s.hash => o.records.saturating_add(1),
            _ => 1,
        };
        out.insert(
            s.slot,
            Before {
                hash: s.hash,
                at: e.offset,
                len: e.len,
                records,
            },
        );
    }
    out
}
