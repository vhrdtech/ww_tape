//! Levels chunks and summaries: what the writer makes reads back, whole and with bytes flipped, and hostile ones never
//! panic nor unpack past the caps.

use std::sync::Arc;

use crate::hostile::{self, Draw};
use ww_tape::levels::{
    BankShape, LEVELS_COST_MAX, LevelBuf, LevelsChunk, LevelsChunkBuilder, LevelsSummary,
    StretchBuf, UpTo,
};
use ww_tape::{Block, ItemNum, TrackId, TrackNum};

/// Read everything a levels chunk says; every tick lies in the chunk and rises. How many changes read.
fn walk(c: &LevelsChunk<'_, '_>) -> u64 {
    let head = c.head();
    let (mut stretch, mut level) = (StretchBuf::default(), LevelBuf::default());
    let (mut read, mut unpacked) = (0u64, 0usize);
    for e in c.directory().entries() {
        assert!(head.first_tick <= e.first, "a stretch starts in its chunk");
        assert!(e.first <= e.last, "a stretch ends after it starts");
        assert!(e.last <= head.latest_end, "a stretch ends in its chunk");
        if e.is_gap() || c.changes(e, &mut stretch).is_err() {
            continue;
        }
        let ticks = stretch.ticks();
        assert!(ticks.is_sorted(), "ticks rise");
        assert_eq!(
            (ticks.first(), ticks.last()),
            (Some(&e.first), Some(&e.last)),
            "a stretch has the ticks its entry says"
        );
        read += ticks.len() as u64;
        unpacked += ticks.len() * (8 + stretch.levels().value.len() / ticks.len() * 8);
    }
    // a word a plane at least, where the cost counts bytes: at most 8 times it
    assert!(unpacked <= 8 * LEVELS_COST_MAX, "unpacked past the cap");
    assert!(read <= u64::from(head.count), "no more changes than said");
    for signal in 0..=8 {
        let _ = c.level_at_start(signal, &mut level);
        let _ = c.level_at(
            signal,
            UpTo::After(head.last_tick),
            &mut stretch,
            &mut level,
        );
    }
    read
}

fn read_chunk(block: &[u8], shape: &BankShape) -> Option<u64> {
    let c = Block::read(block).ok()?.chunk()?;
    LevelsChunk::read(c, shape).ok().map(|c| walk(&c))
}

/// `tape-levels`: any bytes as a chunk and a summary of a bank, then changes drawn from the input written, read back,
/// and read with a byte flipped.
pub fn levels(data: &[u8]) {
    let mut d = Draw::new(data);
    let shape: Arc<BankShape> = hostile::levels_bank(&mut d);
    let _ = read_chunk(data, &shape);
    let _ = LevelsSummary::read(data, &shape);
    let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
    for first in [0u64, 9] {
        let end = hostile::levels_fill(&mut d, &mut b);
        let changes = b.changes();
        let made = b.finish(end).expect("an end past the last change");
        let head = made.head(TrackId::new(1), TrackNum::new(1), ItemNum::new(first));
        let columns = made.columns().map(|(s, bytes)| (s, bytes.to_vec()));
        let mut block = hostile::levels_chunk(&head, &columns);
        assert_eq!(read_chunk(&block, &shape), Some(u64::from(changes)));
        let at = d.below(block.len());
        block[at] ^= d.u8();
        if let Some(c) = Block::salvage(&block).ok().and_then(|b| b.chunk())
            && let Ok(c) = LevelsChunk::read(c, &shape)
        {
            walk(&c);
        }
    }
}

/// `tape-levels-hostile`: a chunk and a summary with hostile numbers, their CRCs right.
pub fn levels_hostile(data: &[u8]) {
    let (shape, chunk, summary) = hostile::levels(data);
    let _ = read_chunk(&chunk, &shape);
    if Block::read(&summary).is_ok()
        && let Ok(s) = LevelsSummary::read(&summary, &shape)
    {
        let signals = s.signals();
        assert!(
            signals.is_sorted_by(|a, b| a.signal < b.signal),
            "a row a signal, by number"
        );
        for one in signals {
            assert!(s.start <= one.first, "a change in the run");
            assert!(one.first <= one.last, "the last change after the first");
            assert!(one.last <= s.end, "the last change in the run");
        }
    }
}
