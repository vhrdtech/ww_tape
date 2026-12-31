use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use alloc::vec;

use super::*;
use crate::chunk::{chunk_len, write_chunk};
use crate::{Block, BlockId, BlockKind, Chunk, ItemNum, SessionTag, TrackId, TrackNum};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// The nine levels' codes, those of two and four levels first.
const CODES: [u64; 9] = [0, 1, 2, 3, 4, 5, 7, 11, 15];

/// A level as its four planes.
type Level = [Vec<u64>; 4];

fn planes(l: &Level) -> Planes<'_> {
    Planes {
        value: &l[0],
        other: Some(&l[1]),
        strength: Some(Strength {
            weak: &l[2],
            special: &l[3],
        }),
    }
}

fn owned(p: Planes<'_>, i: usize, words: usize) -> Level {
    let part = p.part(i, 1, words).unwrap();
    part.by_number()
        .map(|p| p.map_or(vec![0; words], <[u64]>::to_vec))
}

fn random_level(r: &mut Rng, s: Signal) -> Level {
    let codes = match s.alphabet {
        Alphabet::Two => 2,
        Alphabet::Four => 4,
        Alphabet::Nine => 9,
    };
    let mut l = [(); 4].map(|()| vec![0; s.width.words()]);
    for w in 0..s.width.wires() {
        // mostly 0 and 1, as signals are
        let n = if r.below(8) == 0 { codes } else { 2 };
        let code = CODES[r.below(n) as usize];
        for (p, plane) in l.iter_mut().enumerate() {
            plane[w / 64] |= (code >> p & 1) << (w % 64);
        }
    }
    l
}

fn random_shape(r: &mut Rng, n: usize) -> Arc<BankShape> {
    let signals = (0..n).map(|_| Signal {
        width: SignalWidth::new([1, 1, 1, 4, 16, 32, 64, 65, 200][r.below(9) as usize]).unwrap(),
        alphabet: [Alphabet::Two, Alphabet::Four, Alphabet::Nine][r.below(3) as usize],
    });
    Arc::new(BankShape::new(signals.collect::<Vec<_>>()).unwrap())
}

/// A later version may add a column after the three: a reader of today reads the chunk without it.
#[test]
fn a_fourth_column_is_passed_over() {
    let mut r = Rng(8);
    let shape = random_shape(&mut r, 20);
    let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
    let want = fill(&mut r, &mut b, &mut vec![None; 20], 500);
    let c = b.finish(1_000_000).unwrap();
    let head = c.head(
        TrackId::new(7),
        TrackNum::try_new(3).unwrap(),
        ItemNum::new(0),
    );
    let more = [0xa5; 300];
    let [frame, directory, stretches] = c.columns();
    let spec = crate::ColumnSpec {
        kind: crate::ColumnKind::Other(200),
        codec: crate::Codec::RAW,
        param: 0,
        len: more.len(),
    };
    let columns = [frame, directory, stretches, (spec, &more[..])];
    let mut buf = vec![0; chunk_len(&head, &columns.map(|c| c.0), 0)];
    let id = BlockId::new(SessionTag::writable(5), 0);
    write_chunk(&mut buf, id, &head, &columns, 0).unwrap();
    let c = LevelsChunk::read(chunk_of(&buf), &shape).unwrap();
    assert_eq!(told(&c, &shape), want);
}

fn block_of(c: &LevelsColumns, first_item: u64) -> Vec<u8> {
    let head = c.head(
        TrackId::new(7),
        TrackNum::try_new(3).unwrap(),
        ItemNum::new(first_item),
    );
    let columns = c.columns();
    let mut buf = vec![0; chunk_len(&head, &columns.map(|c| c.0), 0)];
    let id = BlockId::new(SessionTag::writable(5), 0);
    let n = write_chunk(&mut buf, id, &head, &columns, 0).unwrap();
    assert_eq!(n, buf.len());
    buf
}

fn chunk_of(block: &[u8]) -> Chunk<'_> {
    let b = Block::read(block).unwrap();
    assert_eq!(b.kind, BlockKind::Levels);
    b.chunk().unwrap()
}

/// What a signal does in a chunk: its level at the start, then each change, None where it is not known from there.
type Told = (Option<Level>, Vec<(i64, Option<Level>)>);

/// Everything a chunk says, signal by signal; a damaged stretch as a level not known from its first change on.
fn told(c: &LevelsChunk<'_, '_>, shape: &BankShape) -> Vec<Told> {
    let mut start = LevelBuf::default();
    let mut buf = StretchBuf::default();
    (0..shape.signals().len() as u32)
        .map(|signal| {
            let words = c.width(signal).unwrap().words();
            let known = c.level_at_start(signal, &mut start);
            let level = known.then(|| owned(start.planes(), 0, words));
            let mut changes = vec![];
            for e in c.directory().of_signal(signal) {
                if e.is_gap() || c.changes(e, &mut buf).is_err() {
                    changes.push((e.first, None));
                    continue;
                }
                for (i, t) in buf.ticks().iter().enumerate() {
                    changes.push((*t, Some(owned(buf.levels(), i, words))));
                }
            }
            (level, changes)
        })
        .collect()
}

/// Fill one chunk of random changes and gaps, signals in any order; returns what it must say.
fn fill(r: &mut Rng, b: &mut LevelsChunkBuilder, now: &mut [Option<Level>], n: usize) -> Vec<Told> {
    let shape = b.shape().clone();
    let mut told: Vec<Told> = now.iter().map(|l| (l.clone(), vec![])).collect();
    let mut at: BTreeMap<u32, i64> = BTreeMap::new();
    let start = b.start_tick();
    for _ in 0..n {
        // some signals change far more often
        let signal = (r.below(shape.signals().len() as u64) * r.below(4) / 3) as u32;
        let s = shape.signal(signal).unwrap();
        let t = at.entry(signal).or_insert(start);
        *t += r.below(5) as i64 * 10;
        let i = signal as usize;
        if r.below(50) == 0 {
            b.gap(signal, *t, GapCause((r.below(5) * 50) as u8))
                .unwrap();
            if now[i].take().is_some() {
                told[i].1.push((*t, None));
            }
            continue;
        }
        let level = random_level(r, s);
        let taken = b.push(signal, &[*t], planes(&level)).unwrap();
        let changed = now[i].as_ref() != Some(&level);
        assert_eq!(taken, u32::from(changed));
        if changed {
            now[i] = Some(level.clone());
            told[i].1.push((*t, Some(level)));
        }
    }
    told
}

#[test]
fn random_banks_come_back_equal() {
    let mut r = Rng(21);
    for signals in [1, 2, 30, 300] {
        let shape = random_shape(&mut r, signals);
        let mut b = LevelsChunkBuilder::new(shape.clone(), -500, 1 << 20);
        let mut now: Vec<Option<Level>> = vec![None; signals];
        for (i, l) in now.iter_mut().enumerate().filter(|(i, _)| i % 3 != 0) {
            let level = random_level(&mut r, shape.signals()[i]);
            b.set_start(i as u32, planes(&level)).unwrap();
            *l = Some(level);
        }
        let mut end = 0;
        for n in [0, 1, 7, 900, 12_000] {
            let want = fill(&mut r, &mut b, &mut now, n);
            let changes = b.changes();
            let last = want.iter().flat_map(|w| &w.1).map(|c| c.0).max();
            end = last.unwrap_or(end).max(end) + 3;
            let block = block_of(&b.finish(end).unwrap(), 11);
            let c = LevelsChunk::read(chunk_of(&block), &shape).unwrap();
            assert_eq!((c.head().count, c.head().latest_end), (changes, end));
            assert!(told(&c, &shape) == want, "{signals} signals, {n} changes");
        }
    }
}

/// A line of many stretches, and one that is the same as another: stored once.
#[test]
fn long_and_identical_lines_come_back_equal() {
    let one = Signal {
        width: SignalWidth::ONE,
        alphabet: Alphabet::Four,
    };
    let shape = Arc::new(BankShape::new([one; 3]).unwrap());
    let mut r = Rng(4);
    let n = 10_000;
    let mut at = 0;
    let ticks: Vec<i64> = (0..n)
        .map(|_| {
            at += 1 + r.below(300) as i64;
            at
        })
        .collect();
    let values: Vec<u64> = (0..n).map(|i| i & 1).collect();
    let mut sizes = vec![];
    for lines in 1..=3 {
        let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
        for signal in 0..lines {
            assert_eq!(
                b.push(signal, &ticks, Planes::of_value(&values)),
                Ok(10_000)
            );
        }
        let block = block_of(&b.finish(at).unwrap(), 0);
        let c = LevelsChunk::read(chunk_of(&block), &shape).unwrap();
        for signal in 0..lines {
            let entries = c.directory().of_signal(signal);
            assert_eq!(entries.len(), 3);
            let mut buf = StretchBuf::default();
            let mut got = vec![];
            for e in entries {
                c.changes(e, &mut buf).unwrap();
                got.extend(buf.ticks().iter().copied().zip(buf.levels().value.to_vec()));
            }
            assert!(
                got.iter()
                    .copied()
                    .eq(ticks.iter().copied().zip(values.iter().copied()))
            );
        }
        sizes.push(block.len());
    }
    assert!(sizes[2] < sizes[0] + 100, "{sizes:?}");
}

/// One flipped byte anywhere in a chunk: a damaged frame or directory loses the chunk, a damaged segment of the
/// stretches the stretches in it and nothing else.
#[test]
fn a_flipped_byte_loses_only_its_stretches() {
    let mut r = Rng(8);
    let shape = random_shape(&mut r, 60);
    let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
    let mut now: Vec<Option<Level>> = vec![None; 60];
    fill(&mut r, &mut b, &mut now, 60_000);
    let block = block_of(&b.finish(1 << 40).unwrap(), 0);
    let whole = LevelsChunk::read(chunk_of(&block), &shape).unwrap();
    let want = told(&whole, &shape);
    let chunk = chunk_of(&block);
    let column = chunk.column(2).unwrap();
    assert!(chunk.segment_count() > 3, "{}", chunk.segment_count());
    let segment = chunk.segment_len();
    for at in (chunk.payload_offset()..block.len() - 4).step_by(block.len() / 40) {
        let mut bad = block.clone();
        bad[at] ^= 0x10;
        assert!(Block::read(&bad).is_err());
        let bad = Block::salvage(&bad).unwrap();
        let bad = bad.chunk().unwrap();
        let hit = (at - chunk.payload_offset()) / segment;
        assert_eq!(bad.bad_segments().collect::<Vec<_>>(), [hit]);
        let front = column.offset.div_ceil(segment);
        let read = match LevelsChunk::read(bad, &shape) {
            Ok(c) => {
                assert!(!c.frame_lost());
                c
            }
            Err(LevelsReadError::Damaged(_)) => {
                assert!(hit < front);
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        let named: BTreeSet<_> = read.lost().map(|e| (e.signal, e.range().start)).collect();
        let mut buf = StretchBuf::default();
        for e in read.directory().entries().iter().filter(|e| !e.is_gap()) {
            let range = e.range();
            let first = (column.offset + range.start) / segment;
            let last = (column.offset + range.end - 1) / segment;
            let lost = (first..=last).contains(&hit);
            assert_eq!(read.changes(e, &mut buf).is_err(), lost);
            assert_eq!(named.contains(&(e.signal, range.start)), lost);
        }
        let got = told(&read, &shape);
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g.0, w.0);
            // what is told is what was written, or that it isn't known
            let mut written = w.1.iter();
            for change in g.1.iter().filter(|c| c.1.is_some()) {
                assert!(written.any(|w| w == change));
            }
        }
    }
}

#[test]
fn a_builder_refuses_what_a_bank_does_not_take() {
    let two = Signal {
        width: SignalWidth::ONE,
        alphabet: Alphabet::Two,
    };
    let shape = Arc::new(BankShape::new([two; 2]).unwrap());
    let mut b = LevelsChunkBuilder::new(shape.clone(), 100, 1 << 20);
    let v = Planes::of_value;
    let x = Planes {
        value: &[1],
        other: Some(&[1]),
        strength: None,
    };
    assert_eq!(b.push(2, &[100], v(&[1])), Err(LevelsPushError::Signal(2)));
    assert_eq!(b.push(0, &[100], x), Err(LevelsPushError::Alphabet));
    let order = |at, after| Err(LevelsPushError::Order { at, after });
    assert_eq!(b.push(0, &[99], v(&[1])), order(99, 100));
    assert_eq!(
        b.push(0, &[105, 104], v(&[1, 0])),
        Err(LevelsPushError::Falling)
    );
    assert_eq!(b.push(0, &[105, 106], v(&[1, 0])), Ok(2));
    assert_eq!(b.push(0, &[105], v(&[1])), order(105, 106));
    assert_eq!(
        b.push(1, &[101], v(&[1])),
        Ok(1),
        "another signal's time is its own"
    );
    assert!(b.set_start(1, v(&[0])).is_err());
    assert_eq!(
        b.finish(105).unwrap_err(),
        LevelsPushError::Order {
            at: 105,
            after: 106
        }
    );
    assert_eq!(b.changes(), 3, "a refusal takes nothing");
    let c = b.finish(106).unwrap();
    assert_eq!((c.changes, c.start, c.last, c.end), (3, 100, 106, 106));
    assert_eq!(
        b.push(0, &[106], v(&[1])),
        Ok(1),
        "a tick may go on in the next chunk"
    );
    assert_eq!(BankShape::new([]), Err(BankError::Signals));
}

/// The causes of gaps come back, one no reader knows too.
#[test]
fn a_gap_keeps_its_cause() {
    let one = Signal {
        width: SignalWidth::ONE,
        alphabet: Alphabet::Two,
    };
    let shape = Arc::new(BankShape::new([one; 2]).unwrap());
    let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
    let causes = [GapCause::NOT_KNOWN, GapCause::DROPPED, GapCause(255)];
    for (t, cause) in (0..).step_by(10).zip(causes) {
        b.push(1, &[t], Planes::of_value(&[1])).unwrap();
        b.gap(1, t + 5, cause).unwrap();
    }
    let block = block_of(&b.finish(30).unwrap(), 0);
    let c = LevelsChunk::read(chunk_of(&block), &shape).unwrap();
    let gaps = c.directory().of_signal(1).iter().filter(|e| e.is_gap());
    assert!(
        gaps.map(|e| (e.first, e.cause))
            .eq([5, 15, 25].into_iter().zip(causes))
    );
}

/// Damage in bytes that several signals share is named for each of them.
#[test]
fn damage_in_shared_bytes_names_every_signal() {
    let one = Signal {
        width: SignalWidth::ONE,
        alphabet: Alphabet::Two,
    };
    let shape = Arc::new(BankShape::new([one; 4]).unwrap());
    let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
    let mut r = Rng(3);
    let mut at = 0;
    let ticks: Vec<i64> = (0..5 * 4096)
        .map(|_| {
            at += 1 + r.below(1 << 40) as i64;
            at
        })
        .collect();
    let values: Vec<u64> = (0..5 * 4096).map(|i| i & 1).collect();
    for signal in [0, 1, 3] {
        b.push(signal, &ticks, Planes::of_value(&values)).unwrap();
    }
    let mut block = block_of(&b.finish(at).unwrap(), 0);
    let at = block.len() - 100;
    block[at] ^= 1;
    let c = Block::salvage(&block).unwrap().chunk().unwrap();
    let c = LevelsChunk::read(c, &shape).unwrap();
    let lost: Vec<(u32, i64)> = c.lost().map(|e| (e.signal, e.first)).collect();
    let of = |s| lost.iter().filter(move |l| l.0 == s).map(|l| l.1);
    assert!(of(0).count() > 0 && of(0).count() < 5);
    assert!(of(0).eq(of(1)) && of(0).eq(of(3)), "{lost:?}");
}

/// A frame damaged alone leaves every change of the chunk, and no level before a signal's first.
#[test]
fn a_damaged_frame_loses_no_change() {
    let mut r = Rng(5);
    let wide = Signal {
        width: SignalWidth::new(65_535).unwrap(),
        alphabet: Alphabet::Two,
    };
    let shape = Arc::new(BankShape::new([wide; 20]).unwrap());
    let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
    for signal in 0..20 {
        b.set_start(signal, planes(&random_level(&mut r, wide)))
            .unwrap();
    }
    let level = random_level(&mut r, wide);
    b.push(4, &[7], planes(&level)).unwrap();
    let mut block = block_of(&b.finish(9).unwrap(), 0);
    let at = chunk_of(&block).payload_offset() + 10;
    block[at] ^= 1;
    let c = Block::salvage(&block).unwrap().chunk().unwrap();
    let c = LevelsChunk::read(c, &shape).unwrap();
    assert!(c.frame_lost());
    assert_eq!(c.lost().count(), 0);
    let told = told(&c, &shape);
    assert!(told.iter().all(|t| t.0.is_none()));
    assert_eq!(told[4].1, [(7, Some(level))]);
}

/// A small directory that names one wide stretch again and again is refused before anything is unpacked.
#[test]
fn shared_stretches_unpack_to_a_named_limit() {
    let wide = Signal {
        width: SignalWidth::new(65_535).unwrap(),
        alphabet: Alphabet::Nine,
    };
    let shape = BankShape::new([wide; 1]).unwrap();
    let cost = cost(wide) + directory::ENTRY_LEN_MAX;
    for (n, fits) in [
        (LEVELS_COST_MAX / cost, true),
        (LEVELS_COST_MAX / cost + 1, false),
    ] {
        let row = |i: usize| directory::Row {
            signal: 0,
            changes: 1,
            first: 0,
            last: 0,
            seen: LevelSet::TWO,
            place: if i == 0 { 2 * 40 } else { 1 },
        };
        let rows: Vec<_> = (0..n).map(row).collect();
        let mut bytes = vec![];
        directory::encode(&rows, 0, shape.check(), &mut bytes);
        let totals = directory::Totals {
            start: 0,
            last: 0,
            end: 0,
            changes: n as u32,
            bytes: 40,
        };
        let read = Directory::read(crate::Codec::RAW, &bytes, &shape, totals);
        assert_eq!(read.err(), (!fits).then_some(DirectoryError::Cost));
    }
}

/// A chunk made of changed column bytes, its CRCs right: an error or levels a signal takes, never a panic.
#[test]
fn changed_columns_never_panic() {
    let mut r = Rng(13);
    let shape = random_shape(&mut r, 20);
    let mut b = LevelsChunkBuilder::new(shape.clone(), 0, 1 << 20);
    let mut now: Vec<Option<Level>> = vec![None; 20];
    fill(&mut r, &mut b, &mut now, 500);
    let c = b.finish(1 << 30).unwrap();
    let head = c.head(
        TrackId::new(7),
        TrackNum::try_new(3).unwrap(),
        ItemNum::new(0),
    );
    let mut read = 0;
    for _ in 0..4_000 {
        let columns = c.columns();
        let mut bytes = columns.map(|(_, b)| b.to_vec());
        let which = r.below(3) as usize;
        let i = r.below(bytes[which].len() as u64) as usize;
        bytes[which][i] = r.next() as u8;
        let changed = [0, 1, 2].map(|k| (columns[k].0, bytes[k].as_slice()));
        let mut block = vec![0; chunk_len(&head, &columns.map(|c| c.0), 0)];
        let id = BlockId::new(SessionTag::writable(5), 0);
        write_chunk(&mut block, id, &head, &changed, 0).unwrap();
        if let Ok(c) = LevelsChunk::read(chunk_of(&block), &shape) {
            read += 1;
            told(&c, &shape);
        }
    }
    assert!(read > 100, "{read}");
}
