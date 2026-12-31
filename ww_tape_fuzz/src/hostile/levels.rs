//! Chunks and summaries of a levels track: the frame's bytes, the numbers of the directory (step, counts, signals,
//! times, levels seen, places), those of a summary's rows, and bytes of the stretches.

use std::sync::Arc;

use super::{Draw, HEADER_FIELDS, SESSION, hit_some, seal};
use ww_tape::chunk::{chunk_len, write_chunk};
use ww_tape::levels::{
    Alphabet, BANK_SIGNALS_MAX, BankShape, GapCause, LEVELS_CHANGES_MAX, LEVELS_STRETCHES_MAX,
    LevelsChunk, LevelsChunkBuilder, LevelsSummaries, Planes, STRETCH_CHANGES_MAX, Signal,
    SignalWidth, Strength,
};
use ww_tape::{Block, BlockId, Codec, ItemNum, TrackId, TrackNum};
use ww_tape_codecs::varint::{Reader, push_uvar};

/// Bytes before the body of a levels summary, which has no scale.
const SUMMARY_BODY_AT: usize = super::HEADER_LEN + ww_tape_summary::SUMMARY_FIXED_LEN;
/// The bank's check, which the directory and a summary's body start with.
const CHECK_LEN: usize = 4;
/// The nine levels' codes, those of two and four levels first.
const CODES: [u64; 9] = [0, 1, 2, 3, 4, 5, 7, 11, 15];

/// A bank of one to six signals drawn from the input.
pub(crate) fn bank(d: &mut Draw<'_>) -> Arc<BankShape> {
    let signals: Vec<Signal> = (0..d.range(1, 6))
        .map(|_| Signal {
            width: SignalWidth::new([1, 1, 3, 8, 64, 65, 200][d.below(7)]).expect("1 to 200 wires"),
            alphabet: [Alphabet::Two, Alphabet::Four, Alphabet::Nine][d.below(3)],
        })
        .collect();
    Arc::new(BankShape::new(signals).expect("a small bank"))
}

/// Give `b` changes and gaps drawn from the input; the tick after the last.
pub(crate) fn fill(d: &mut Draw<'_>, b: &mut LevelsChunkBuilder) -> i64 {
    let mut at = b.start_tick();
    let signals = b.shape().signals().to_vec();
    let mut r = d.bits();
    for _ in 0..d.below(200) {
        at += i64::from(r.u8() >> 5) * 8;
        let signal = r.below(signals.len());
        let s = signals[signal];
        let number = u32::try_from(signal).expect("at most 6 signals");
        if r.below(20) == 0 {
            b.gap(number, at, GapCause(r.u8())).expect("ticks rise");
            continue;
        }
        let codes = match s.alphabet {
            Alphabet::Two => 2,
            Alphabet::Four => 4,
            Alphabet::Nine => 9,
        };
        let mut level = [(); 4].map(|()| vec![0u64; s.width.words()]);
        for w in 0..s.width.wires() {
            let code = CODES[r.below(codes)];
            for (p, plane) in level.iter_mut().enumerate() {
                plane[w / 64] |= (code >> p & 1) << (w % 64);
            }
        }
        let planes = Planes {
            value: &level[0],
            other: Some(&level[1]),
            strength: Some(Strength {
                weak: &level[2],
                special: &level[3],
            }),
        };
        b.push(number, &[at], planes)
            .expect("a level of the signal");
    }
    at + 1
}

/// A column's bytes, unpacked.
fn plain(codec: Codec, bytes: &[u8]) -> Vec<u8> {
    if codec != Codec::LZ4 {
        return bytes.to_vec();
    }
    let mut out = vec![0; ww_tape::lz4::lz4_decoded_len(bytes).expect("an lz4 column")];
    ww_tape::lz4::lz4_decode(bytes, &mut out).expect("an lz4 column");
    out
}

/// `bytes`, numbers after the bank's check, with hostile values over some of them, or the check itself hit.
fn numbers(d: &mut Draw<'_>, bytes: &[u8], len: usize) -> Vec<u8> {
    let (check, rest) = bytes.split_at(CHECK_LEN);
    let mut out = check.to_vec();
    if d.below(16) == 1 {
        out[d.below(CHECK_LEN)] ^= d.u8();
    }
    let mut r = Reader(rest);
    let mut all: Vec<u64> = std::iter::from_fn(|| r.uvar()).collect();
    const CAPS: [u64; 5] = [
        STRETCH_CHANGES_MAX as u64,
        LEVELS_CHANGES_MAX as u64,
        LEVELS_STRETCHES_MAX as u64,
        BANK_SIGNALS_MAX as u64,
        ww_tape::levels::STRETCH_BITS_MAX as u64,
    ];
    for _ in 0..d.below(4) {
        let i = d.below(all.len());
        let own = [all[i], all.len() as u64, len as u64];
        all[i] = d.value(64, &CAPS, &own);
    }
    if d.below(16) == 1 {
        all.pop();
    }
    for v in all {
        push_uvar(&mut out, v);
    }
    out
}

/// A bank with a chunk of it and the summary of that chunk, hostile values in both; an empty block where the head's
/// values are none a chunk is written with.
pub fn levels(data: &[u8]) -> (Arc<BankShape>, Vec<u8>, Vec<u8>) {
    let mut d = Draw::new(data);
    let d = &mut d;
    let shape = bank(d);
    let mut b = LevelsChunkBuilder::new(shape.clone(), i64::from(d.u16()) - 100, 1 << 20);
    let end = fill(d, &mut b);
    let made = b.finish(end).expect("an end past the last change");
    let (id, track) = (TrackId::new(1), TrackNum::new(1));
    let mut head = made.head(id, track, ItemNum::new(u64::from(d.u8())));
    let mut columns = made.columns().map(|(spec, bytes)| (spec, bytes.to_vec()));

    let summary = {
        let block = chunk(&head, &columns);
        let block = Block::read(&block).expect("written good");
        let c = LevelsChunk::read(block.chunk().expect("a chunk"), &shape).expect("written good");
        let mut open = LevelsSummaries::default();
        open.add(&head, c.directory());
        let all = open.finish();
        let s = all.first().expect("a summary of one chunk");
        let seq = BlockId::new(SESSION, 2);
        let mut block = s.block(seq, id, track, shape.check()).expect("it fits");
        let len = block.len();
        let body = &block[SUMMARY_BODY_AT..len - CHECK_LEN];
        // the codec stands between the check and the numbers
        if body[CHECK_LEN] == Codec::RAW.0 {
            let packed = [&body[..CHECK_LEN], &body[CHECK_LEN + 1..]].concat();
            let hit = numbers(d, &packed, len);
            let new = [&hit[..CHECK_LEN], &[Codec::RAW.0], &hit[CHECK_LEN..]].concat();
            block.truncate(SUMMARY_BODY_AT);
            block.extend(new);
            block.extend([0; 4]);
            let total = u32::try_from(block.len()).expect("a small block");
            block[8..12].copy_from_slice(&total.to_le_bytes());
        }
        let fields = d.below(2);
        hit_some(d, &mut block, &HEADER_FIELDS[..fields]);
        seal(&mut block);
        block
    };

    let len = columns.iter().map(|c| c.1.len()).sum();
    let [frame, directory, stretches] = &mut columns;
    *frame = (frame.0, plain(frame.0.codec, &frame.1));
    if d.bool() && !frame.1.is_empty() {
        let at = d.below(frame.1.len());
        frame.1[at] ^= d.u8();
    }
    directory.1 = numbers(d, &plain(directory.0.codec, &directory.1), len);
    for _ in 0..d.below(4) {
        let at = d.below(stretches.1.len());
        if let Some(b) = stretches.1.get_mut(at) {
            *b ^= d.u8();
        }
    }
    for (spec, bytes) in [frame, directory] {
        (spec.codec, spec.len) = (Codec::RAW, bytes.len());
    }
    match d.u8() % 8 {
        1 => head.count = d.value(32, &[u64::from(LEVELS_CHANGES_MAX)], &[]) as u32,
        2 => head.last_tick = d.u64().cast_signed(),
        3 => (head.last_tick, head.latest_end) = (i64::MAX, i64::MAX),
        _ => {}
    }
    (shape, chunk(&head, &columns), summary)
}

/// The chunk block of `columns`; empty when the writer refuses the head.
pub(crate) fn chunk(
    head: &ww_tape::ChunkHead,
    columns: &[(ww_tape::ColumnSpec, Vec<u8>); 3],
) -> Vec<u8> {
    let columns = columns.each_ref().map(|(s, b)| (*s, &b[..]));
    let mut buf = vec![0; chunk_len(head, &columns.map(|c| c.0), 0)];
    match write_chunk(&mut buf, BlockId::new(SESSION, 1), head, &columns, 0) {
        Ok(n) => {
            buf.truncate(n);
            buf
        }
        Err(_) => vec![],
    }
}
