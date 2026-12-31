//! The rows of a close by a writer from before the levels track, which left the chunks it wrote on after out of them.

use alloc::vec::Vec;

use crate::index::IndexEntry;
use crate::piece::{OwnerId, TrackHash, TrackRange, UnitHash};
use crate::reader::{ByteSource, TapeReader};
use crate::state::Slot;
use crate::writer::WriteError;
use crate::{Block, BlockKind, Describe, TrackId, TrackNum};
use shrink_wrap::prelude::*;

/// Whether `listed` has a levels chunk before `close_at` without the hash its writer lists it with: found again by its
/// head.
pub(super) fn any(listed: &[IndexEntry], close_at: u64) -> bool {
    listed.iter().any(|e| {
        e.kind == BlockKind::Levels && e.offset < close_at && e.unit.is_none() && !e.unhashed
    })
}

/// Add to `rows`, the first piece's close's, the levels chunks among `listed` that they don't count, each read for its
/// unit hash, which its entry takes too. The close's rows count a track's first chunks, so the rest are its last.
pub(super) fn add_uncounted<B: ByteSource>(
    reader: &TapeReader<B>,
    listed: &mut [IndexEntry],
    close_at: u64,
    rows: &mut Vec<TrackRange>,
) -> Result<(), WriteError<B::Error>> {
    let mut met: Vec<(TrackId, TrackNum, u32)> = Vec::new();
    let mut buf = Vec::new();
    let levels = |e: &&mut IndexEntry| e.kind == BlockKind::Levels && e.offset < close_at;
    for e in listed.iter_mut().filter(levels) {
        let Some(number) = e.track() else {
            continue;
        };
        let of = |r: &TrackRange| r.track_id == e.track_id && r.track_number == number;
        let known = met.iter().position(|m| (m.0, m.1) == (e.track_id, number));
        let known = known.unwrap_or_else(|| {
            let counted = rows.iter().find(|r| of(r)).map_or(0, |r| r.chunks);
            met.push((e.track_id, number, counted));
            met.len().saturating_sub(1)
        });
        let Some((.., left)) = met.get_mut(known) else {
            continue;
        };
        if *left > 0 {
            *left = left.saturating_sub(1);
            continue;
        }
        let unit = unit_of(reader, e, &mut buf)?;
        e.unit = unit.unwrap_or(e.unit);
        let fresh = TrackRange {
            track_id: e.track_id,
            track_number: number,
            chunks: 0,
            first_item: e.first_item,
            items: 0,
            first_tick: e.first_tick,
            last_tick: e.last_tick,
            latest_end: e.latest_end,
            owner: OwnerId::NONE,
            hash: TrackHash::START,
            records: 0,
            incomplete: false,
        };
        if !rows.iter().any(of) {
            let owner = owner_of(reader, close_at, number, e.track_id)?;
            rows.push(TrackRange { owner, ..fresh });
        }
        if let Some(r) = rows.iter_mut().find(|r| of(r)) {
            r.chunks = r.chunks.saturating_add(1);
            r.items = r.first_item.saturating_offset_to(e.end_item());
            r.first_tick = r.first_tick.min(e.first_tick);
            r.last_tick = r.last_tick.max(e.last_tick);
            r.latest_end = r.latest_end.max(e.latest_end);
            match unit {
                Some(unit) => r.hash = r.hash.then(&unit),
                None => r.incomplete = true,
            }
        }
    }
    Ok(())
}

/// The unit hash of the chunk `e` names; None where the block doesn't read whole, or none was hashed.
fn unit_of<B: ByteSource>(
    reader: &TapeReader<B>,
    e: &IndexEntry,
    buf: &mut Vec<u8>,
) -> Result<Option<UnitHash>, WriteError<B::Error>> {
    if e.unhashed {
        return Ok(None);
    }
    reader.read_bytes(0, e, buf).map_err(WriteError::Read)?;
    if Block::read(buf).is_err() {
        return Ok(None);
    }
    let read = crate::piece::hash_block(&mut blake3::Hasher::new(), buf, None);
    Ok(read.map(|(c, payload)| TrackHash::chunk_unit(&c, &payload)))
}

/// The owner track `number` of id `id` is defined with before `close_at`; none where no definition of it reads.
fn owner_of<B: ByteSource>(
    reader: &TapeReader<B>,
    close_at: u64,
    number: TrackNum,
    id: TrackId,
) -> Result<OwnerId, WriteError<B::Error>> {
    let slot = Slot::Track { number };
    let defs = reader
        .definitions_of(0, close_at, |s| *s == slot)
        .map_err(WriteError::Read)?;
    let item = defs
        .items
        .get(&slot)
        .map(|s| Describe::from_ww_bytes(&s.item));
    Ok(match item {
        Some(Ok(Describe::Track(t))) if t.id() == id => OwnerId(t.owner),
        _ => OwnerId::NONE,
    })
}
