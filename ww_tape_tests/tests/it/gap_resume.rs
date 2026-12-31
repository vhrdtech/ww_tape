//! A resume whose sink refuses to cut the torn end, as Windows does with a file a reader maps: the writer goes on past
//! it on the next resume place, and readers take the bytes between for a gap (WRITE-2).

use std::io::Write as _;

use ww_tape::Slot;
use ww_tape::{
    Block, BlockKind, Definitions, FileBlocks, FileError, GroupItem, GroupPut, Layout, MemError,
    MemPieces, MemSink, PieceTapes, Recovery, Resumed, SyncPolicy, TapeReader, TapeSink,
    TapeWriter, TrackNum, WriteError, WriterOptions,
};
use ww_tape_fs::follow::{ChainFollower, FollowOptions};
use ww_tape_fs::mapped::MappedTape;

use crate::keyed_carry::boundaries;
use crate::pieces::{chunk, column};
use crate::reclose::write;

/// Why a [Refusing] sink failed.
#[derive(Debug)]
pub(crate) enum SinkError {
    Mem(MemError),
    /// The cut is refused, the bytes as they were.
    InUse,
}

impl core::fmt::Display for SinkError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Mem(e) => write!(f, "{e}"),
            Self::InUse => f.write_str("the bytes are in use"),
        }
    }
}

impl core::error::Error for SinkError {}

impl From<MemError> for SinkError {
    fn from(e: MemError) -> Self {
        Self::Mem(e)
    }
}

/// A memory sink that refuses every cut.
pub(crate) struct Refusing(pub(crate) MemSink);

impl TapeSink for Refusing {
    type Error = SinkError;
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        Ok(self.0.write_all(bytes)?)
    }
    fn sync(&mut self) -> Result<(), SinkError> {
        Ok(self.0.sync()?)
    }
    fn close(&mut self) -> Result<(), SinkError> {
        Ok(self.0.close()?)
    }
    fn size(&self) -> Result<u64, SinkError> {
        Ok(self.0.size()?)
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), SinkError> {
        Ok(self.0.read_at(offset, buf)?)
    }
    fn truncate(&mut self, _len: u64) -> Result<(), SinkError> {
        Err(SinkError::InUse)
    }
    fn refuses_cut(error: &SinkError) -> bool {
        matches!(error, SinkError::InUse)
    }
    fn base(&self) -> u64 {
        self.0.base()
    }
    fn rebase(&mut self, base: u64) -> Result<(), SinkError> {
        Ok(self.0.rebase(base)?)
    }
}

type Refused = WriteError<SinkError>;

/// The options of the tests with `layout`.
fn options(layout: Layout) -> WriterOptions {
    WriterOptions {
        layout,
        ..crate::resume::options(0)
    }
}

/// The layouts with gaps the tests write.
pub(crate) fn layouts() -> [Layout; 2] {
    [
        Layout::UNALIGNED.on_sd_card(),
        Layout {
            gap_max: exact_units::Bytes::new(32 << 20),
            resume_align: exact_units::Bytes::new(4096),
            ..Layout::ALIGNED
        },
    ]
}

/// The definitions of the tests: the base ones, a track on a second clock, and state tracks 11 and 12.
fn defs() -> Definitions {
    let mut defs = crate::definitions::base_defs().clone();
    let more = [
        crate::definitions::clock(2),
        crate::definitions::track(10, 2),
        crate::definitions::state(11),
        crate::definitions::state(12),
    ];
    crate::definitions::hold(&mut defs, &more).unwrap();
    defs
}

fn begin(layout: Layout) -> TapeWriter<MemSink> {
    let o = options(layout);
    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    w.set_layout(o.layout).unwrap();
    w.set_producer(&o.producer);
    w.set_index_policy(o.index).unwrap();
    w.set_near_policy(o.near);
    w.begin_piece(&crate::resume::head(), &[]).unwrap();
    w
}

/// Records, chunks, puts and groups of puts, with checkpoints between them.
fn fill<S: TapeSink>(w: &mut TapeWriter<S>, from: i64, rounds: i64) {
    let defs = defs();
    for n in from..from + rounds {
        write(w, [n]);
        let (head, bytes) = chunk(0, n as u64);
        w.write_chunk(&defs, &head, &column(&bytes)).unwrap();
        w.put(&defs, TrackNum::new(11), n, &[n as u8; 40]).unwrap();
        let item = [n as u8 ^ 0x80; 40];
        let group = [11, 12].map(|t| GroupPut {
            track: TrackNum::new(t),
            ticks: n,
            item: GroupItem::State(&item),
        });
        w.put_group(&defs, &group).unwrap();
    }
}

fn resume_refusing(
    bytes: &[u8],
    layout: Layout,
) -> Result<(TapeWriter<Refusing>, Resumed), Refused> {
    let mut sink = MemSink::new();
    sink.write_all(bytes).unwrap();
    TapeWriter::resume_on(Refusing(sink), options(layout))
}

/// The bytes `w` wrote, its piece left unclosed.
fn crashed(w: &TapeWriter<Refusing>) -> Vec<u8> {
    w.sink().0.tape().to_vec().unwrap()
}

fn closed(w: TapeWriter<Refusing>) -> Vec<u8> {
    let tape = w.sink().0.tape();
    w.close().unwrap();
    tape.to_vec().unwrap()
}

/// The ticks of the record blocks of data an open of `bytes` lists, in file order.
fn listed(bytes: &[u8]) -> Vec<i64> {
    last_listed(bytes, usize::MAX)
}

/// The last `n` of [listed]; the blocks before them may be damaged.
fn last_listed(bytes: &[u8], n: usize) -> Vec<i64> {
    let r = TapeReader::open(bytes).unwrap();
    let mut blocks = vec![];
    for (i, p) in r.pieces().iter().enumerate() {
        for e in r.entries(i).unwrap() {
            if e.kind == BlockKind::Records && !e.repeat {
                let at = (p.start + e.offset) as usize;
                blocks.push(&bytes[at..at + e.len as usize]);
            }
        }
    }
    blocks[blocks.len().saturating_sub(n)..]
        .iter()
        .map(|b| Block::read(b).unwrap().records().next().unwrap().unwrap())
        .map(|r| r.at.unwrap().ticks)
        .collect()
}

/// The ticks of the record blocks of data a prefix walk of `bytes` hands out, and the gaps it tells as (offset,
/// length), up to where it is cut.
fn walked(bytes: &[u8]) -> (Vec<i64>, Vec<(u64, u64)>) {
    let mut rd = FileBlocks::with_recovery(bytes, Recovery::Prefix);
    let (mut ticks, mut gaps) = (vec![], vec![]);
    while let Some(b) = rd.next_block() {
        match b {
            Ok(b) if b.kind == BlockKind::Records && !b.is_repeat() => {
                ticks.push(b.records().next().unwrap().unwrap().at.unwrap().ticks);
            }
            Ok(_) => {}
            Err(FileError::Gap { offset, len }) => gaps.push((offset, len)),
            Err(_) => break,
        }
    }
    (ticks, gaps)
}

/// `bytes` cut five bytes before the end of its last block of `kind`.
fn torn_in(bytes: &[u8], kind: BlockKind) -> &[u8] {
    let ends = boundaries(bytes);
    let end = ends
        .windows(2)
        .rev()
        .find(|w| Block::read(&bytes[w[0]..w[1]]).unwrap().kind == kind)
        .unwrap()[1];
    &bytes[..end - 5]
}

/// `bytes`, a crash's, resumed on a sink that refuses the cut: every record before the crash and every one after it is
/// read by the walk and the scan. With `far`, also past a checkpoint and by the final index, the closed piece
/// verifies, and a crash of the writer that went on is resumed, on a sink that cuts and on one that doesn't.
fn goes_on(bytes: &[u8], layout: Layout, far: bool, what: &str) {
    let want = walked(bytes).0;
    let (mut w, resumed) = resume_refusing(bytes, layout).unwrap_or_else(|e| panic!("{what}: {e}"));
    let size = bytes.len() as u64;
    assert_eq!(resumed.kept_bytes + resumed.dropped_bytes, size, "{what}");
    let align = u64::from(layout.resume_align.get());
    match resumed.padded_to {
        Some(to) => {
            assert!(to >= size && to < size + 2 * align, "{what}: {to}");
            assert!(to.is_multiple_of(align), "{what}: {to}");
        }
        None => assert_eq!(resumed.dropped_bytes, 0, "{what}"),
    }
    let mut after = want.clone();
    write(&mut w, 1000..1003);
    after.extend(1000..1003);
    let torn = crashed(&w);
    assert_eq!(torn[..bytes.len()], *bytes, "{what}: the bytes stay");
    let (walk, told) = walked(&torn);
    assert_eq!(walk, after, "{what}: walked");
    assert_eq!(listed(&torn), after, "{what}: scanned");
    if let Some(to) = resumed.padded_to {
        assert!(
            told.iter().any(|(at, len)| at + len == to),
            "{what}: {to} not in {told:?}"
        );
    }
    if !far {
        return;
    }
    write(&mut w, 1003..1040);
    after.extend(1003..1040);
    let torn = crashed(&w);
    assert_eq!(listed(&torn), after, "{what}: by its checkpoint");
    crashes_again(&torn[..torn.len() - 7], layout, after.len(), what);
    whole(&closed(w), &after, what);
}

/// `cut`, another crash of a writer that went on past a torn end and wrote `records`, resumed.
fn crashes_again(cut: &[u8], layout: Layout, records: usize, what: &str) {
    let kept = walked(cut).0;
    assert!(kept.len() + 1 >= records, "{what}: at most one torn");
    let mut sink = MemSink::new();
    sink.write_all(cut).unwrap();
    let (mut again, _) = TapeWriter::resume_on(sink, options(layout)).unwrap();
    write(&mut again, 2000..2003);
    let done = crate::reclose::close(again);
    let (mut refused, _) = resume_refusing(cut, layout).unwrap_or_else(|e| panic!("{what}: {e}"));
    write(&mut refused, 2000..2003);
    let expect: Vec<i64> = kept.into_iter().chain(2000..2003).collect();
    for done in [done, closed(refused)] {
        whole(&done, &expect, what);
    }
}

/// The closed piece `bytes` lists the records `want` and verifies.
fn whole(bytes: &[u8], want: &[i64], what: &str) {
    assert_eq!(listed(bytes), want, "{what}: closed");
    assert_eq!(walked(bytes).0, want, "{what}: closed, walked");
    let r = TapeReader::open(bytes).unwrap();
    assert_eq!(r.pieces().len(), 1, "{what}");
    let v = r.verify(0).unwrap();
    assert!(v.holds, "{what}: {v:?}");
}

/// A torn end is written on past, and read, where the cut is refused.
#[test]
fn a_resume_that_cannot_cut_goes_on_past_the_torn_end() {
    for layout in layouts() {
        let mut w = begin(layout);
        let tape = w.sink().tape();
        fill(&mut w, 0, 3);
        write(&mut w, [50]);
        let bytes = tape.to_vec().unwrap();
        goes_on(
            &bytes[..bytes.len() - 9],
            layout,
            true,
            "torn in the last block",
        );
    }
}

/// A torn end behind a pad was never part of the piece: the state item before it stays known to each resume, so the
/// same item put again is no new record. Where the torn record stops on a sector and would have ended within the pad,
/// the pad may be its erased sectors: the item is then unknown and put again.
#[test]
fn a_state_item_stays_known_past_a_pad() {
    let (defs, track) = (defs(), TrackNum::new(11));
    for layout in layouts() {
        for on_sector in [false, true] {
            let what = format!("{layout:?}, torn on a sector: {on_sector}");
            let mut w = begin(layout);
            let tape = w.sink().tape();
            write(&mut w, [1]);
            assert!(w.put(&defs, track, 1, &[7; 40]).unwrap(), "{what}");
            let from = tape.held().unwrap();
            w.put(&defs, TrackNum::new(12), 2, &[8; 1500]).unwrap();
            let end = tape.held().unwrap();
            let sector = from.next_multiple_of(512) + 512;
            assert!(sector + 9 < end, "{what}");
            let cut = usize::try_from(sector).unwrap() + if on_sector { 0 } else { 9 };
            let bytes = tape.to_vec().unwrap();
            let (mut w, resumed) = resume_refusing(&bytes[..cut], layout).unwrap();
            // a record longer than the bytes up to where the writer goes on was cut off
            let erased = on_sector && end <= resumed.padded_to.unwrap();
            write(&mut w, [2]);
            let bytes = crashed(&w);
            let (over, _) = resume_refusing(&bytes, layout).unwrap();
            let done = closed(over);
            let r = TapeReader::open(&done[..]).unwrap();
            let found = r.state_at(0, Slot::State { track }, u64::MAX).unwrap();
            assert_eq!(found.is_whole(), !erased, "{what}: read once closed");
            let (mut again, _) = resume_refusing(&bytes, layout).unwrap();
            for w in [&mut w, &mut again] {
                let written = w.put(&defs, track, 3, &[7; 40]).unwrap();
                assert_eq!(written, erased, "{what}");
            }
        }
    }
}

/// Every how many cuts of a sweep the resumed writer goes far ([goes_on]): a prime, so the cuts meet every offset in
/// a sector and each shard its share.
const FAR: usize = 7;

/// A crash at any byte of a piece, its close among them: shard `shard` of `shards`.
fn every_byte(layout: Layout, (shard, shards): (usize, usize)) {
    let mut w = begin(layout);
    let tape = w.sink().tape();
    fill(&mut w, 0, 1);
    let head = boundaries(&tape.to_vec().unwrap())[2];
    w.close().unwrap();
    let bytes = tape.to_vec().unwrap();
    // before the layout record is whole no reader knows of gaps
    for cut in (head..bytes.len()).skip(shard).step_by(shards) {
        goes_on(
            &bytes[..cut],
            layout,
            cut % FAR == 0,
            &format!("{layout:?} cut at {cut}"),
        );
    }
}

/// A crash at any byte of what is appended to a closed piece, past the append head.
fn every_byte_appended(layout: Layout, (shard, shards): (usize, usize)) {
    let mut w = begin(layout);
    write(&mut w, 0..1);
    let old = crate::reclose::close(w);
    let mut sink = MemSink::new();
    sink.write_all(&old).unwrap();
    let (mut w, _) = TapeWriter::resume_on(sink, options(layout)).unwrap();
    let tape = w.sink().tape();
    fill(&mut w, 10, 1);
    w.close().unwrap();
    let bytes = tape.to_vec().unwrap();
    let first = old.len() + ww_tape::piece::APPEND_HEAD_LEN;
    for cut in (first..bytes.len()).skip(shard).step_by(shards) {
        goes_on(
            &bytes[..cut],
            layout,
            cut % FAR == 0,
            &format!("{layout:?} appended, cut at {cut}"),
        );
    }
}

macro_rules! shards {
    ($($name:ident $shard:literal),*) => {$(
        #[test]
        fn $name() {
            for layout in layouts() {
                every_byte(layout, ($shard, 8));
                every_byte_appended(layout, ($shard, 8));
            }
        }
    )*};
}

shards!(
    a_crash_at_every_byte_is_gone_past_0 0,
    a_crash_at_every_byte_is_gone_past_1 1,
    a_crash_at_every_byte_is_gone_past_2 2,
    a_crash_at_every_byte_is_gone_past_3 3,
    a_crash_at_every_byte_is_gone_past_4 4,
    a_crash_at_every_byte_is_gone_past_5 5,
    a_crash_at_every_byte_is_gone_past_6 6,
    a_crash_at_every_byte_is_gone_past_7 7
);

/// The sink's refusal comes back and every byte stays.
fn keeps_the_refusal(bytes: &[u8], layout: Layout, what: &str) {
    let mut sink = MemSink::new();
    sink.write_all(bytes).unwrap();
    let tape = sink.tape();
    match TapeWriter::resume_on(Refusing(sink), options(layout)) {
        Err(WriteError::Sink { error, .. }) => {
            assert!(matches!(error, SinkError::InUse), "{what}: {error}");
        }
        Err(e) => panic!("{what}: {e}"),
        Ok((_, r)) => panic!("{what}: resumed, {r:?}"),
    }
    assert_eq!(tape.to_vec().unwrap(), bytes, "{what}: left as it was");
}

/// Where a reader would not find what is written after the torn end, the resume fails as the cut does.
#[test]
fn a_torn_end_no_gap_covers_keeps_the_refusal() {
    let small = Layout {
        gap_max: exact_units::Bytes::new(512),
        resume_align: exact_units::Bytes::new(512),
        ..Layout::UNALIGNED
    };
    for (layout, item, what) in [
        (Layout::UNALIGNED, 40, "a layout without gaps"),
        (small, 2000, "a torn end longer than the gap"),
    ] {
        let mut w = begin(layout);
        let tape = w.sink().tape();
        write(&mut w, 0..3);
        w.put(&defs(), TrackNum::new(11), 0, &vec![7; item])
            .unwrap();
        let bytes = tape.to_vec().unwrap();
        keeps_the_refusal(torn_in(&bytes, BlockKind::Records), layout, what);
    }

    let layout = layouts()[0];
    let mut w = begin(layout);
    let tape = w.sink().tape();
    write(&mut w, 0..3);
    let bytes = tape.to_vec().unwrap();
    let ends = boundaries(&bytes);
    keeps_the_refusal(&bytes[..ends[1] + 9], layout, "no layout record kept");

    w.close().unwrap();
    let mut old = tape.to_vec().unwrap();
    old.extend_from_slice(&bytes[ends[1]..ends[1] + 9]);
    keeps_the_refusal(&old, layout, "a closed piece, no append head after it");
}

/// The first chunks of a torn unit are given again, so they never stay under another copy of them.
#[test]
fn a_torn_unit_of_chunks_keeps_the_refusal() {
    let layout = layouts()[0];
    let mut w = begin(layout);
    let tape = w.sink().tape();
    write(&mut w, 0..3);
    let defs = defs();
    let (a, b) = (chunk(0, 0), chunk(0, 1));
    let (ca, cb) = (column(&a.1), column(&b.1));
    let unit = [(&a.0, &ca[..]), (&b.0, &cb[..])].map(|(head, columns)| ww_tape::UnitChunk {
        head,
        columns,
        payload_hash: None,
    });
    w.write_chunk_unit(&defs, &unit).unwrap();
    let bytes = tape.to_vec().unwrap();
    keeps_the_refusal(
        torn_in(&bytes, BlockKind::Events),
        layout,
        "a unit without its last chunk",
    );
}

/// A torn block whose header names more bytes than the file has left after the gap: the walk reads on past it.
#[test]
fn a_walk_goes_on_past_a_torn_block_longer_than_the_rest() {
    let layout = layouts()[0];
    let mut w = begin(layout);
    let tape = w.sink().tape();
    write(&mut w, 0..3);
    w.put(&defs(), TrackNum::new(11), 0, &vec![7; 60_000])
        .unwrap();
    let bytes = tape.to_vec().unwrap();
    let start = *boundaries(&bytes).iter().rev().nth(1).unwrap();
    let torn = &bytes[..start + 700];
    let (mut w, _) = resume_refusing(torn, layout).unwrap();
    write(&mut w, 10..12);
    let done = crashed(&w);
    assert!(done.len() < start + 60_000);
    assert_eq!(walked(&done).0, [0, 1, 2, 10, 11]);
    assert_eq!(listed(&done), [0, 1, 2, 10, 11]);
}

/// A piece in a file of several starts off the resume places a reader counts from the start of the file, so its
/// resume fails as the cut does.
#[test]
fn a_piece_off_the_resume_places_keeps_the_refusal() {
    let layout = layouts()[0];
    let mut w = begin(layout);
    let tape = w.sink().tape();
    write(&mut w, 0..3);
    let piece = tape.to_vec().unwrap();
    for (base, goes_on) in [(512, true), (513, false)] {
        let mut sink = MemPieces::new().create_whole(&0).unwrap();
        sink.write_all(&vec![0; base]).unwrap();
        sink.write_all(&piece[..piece.len() - 5]).unwrap();
        sink.rebase(base as u64).unwrap();
        let r = TapeWriter::resume_on(Refusing(sink), options(layout));
        match r {
            Ok((_, resumed)) => {
                assert!(goes_on, "base {base}");
                assert!(resumed.padded_to.unwrap().is_multiple_of(512));
            }
            Err(WriteError::Sink { error, .. }) => {
                assert!(!goes_on && matches!(error, SinkError::InUse), "base {base}");
            }
            Err(e) => panic!("base {base}: {e}"),
        }
    }
}

/// Readers that hold the file open across the crash read on past the pad: a follower at every stage of the file's
/// growth, a mapped tape at its next refresh.
#[test]
fn a_follower_and_a_mapped_tape_read_on_past_the_pad() {
    for (i, layout) in layouts().into_iter().enumerate() {
        let mut w = begin(layout);
        let tape = w.sink().tape();
        write(&mut w, 0..3);
        w.put(&defs(), TrackNum::new(11), 0, &vec![7; 60_000])
            .unwrap();
        let bytes = tape.to_vec().unwrap();
        // torn inside a long block, whose header names more bytes than the file gets for a while
        let cut = bytes.len() - 50_000;
        let (mut w, resumed) = resume_refusing(&bytes[..cut], layout).unwrap();
        let to = resumed.padded_to.unwrap() as usize;
        write(&mut w, 10..12);
        let (head, column_bytes) = chunk(0, 0);
        w.write_chunk(&defs(), &head, &column(&column_bytes))
            .unwrap();
        write(&mut w, 12..13);
        let bytes = crashed(&w);

        let path = crate::pieces::scratch(&format!("gap_resume_readers_{i}")).join("tape.wwt");
        std::fs::write(&path, &bytes[..cut]).unwrap();
        let mut follower = ChainFollower::new(
            &path,
            FollowOptions {
                tapes: PieceTapes::One,
                ..FollowOptions::default()
            },
        )
        .unwrap();
        let mut ticks = vec![];
        let mut drain = || {
            while let Some(f) = follower.try_next().unwrap() {
                let b = f.block.block();
                if b.kind == BlockKind::Records && !b.is_repeat() {
                    ticks.push(b.records().next().unwrap().unwrap().at.unwrap().ticks);
                }
            }
            ticks.clone()
        };
        assert_eq!(drain(), [0, 1, 2]);
        let mut mapped = MappedTape::open(&path).unwrap();
        assert!(mapped.sealed() <= cut as u64);

        // the pad half written, whole, the first block after it torn, then all
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        let mut at = cut;
        for (end, want) in [
            (cut + (to - cut) / 2, &[0, 1, 2][..]),
            (to, &[0, 1, 2]),
            (to + 40, &[0, 1, 2]),
            (bytes.len(), &[0, 1, 2, 10, 11, 12]),
        ] {
            file.write_all(&bytes[at..end]).unwrap();
            at = end;
            assert_eq!(drain(), want, "{layout:?}, the file {end} bytes long");
        }

        assert!(mapped.refresh().unwrap(), "{layout:?}: more is sealed");
        assert_eq!(mapped.sealed(), bytes.len() as u64);
        let e = mapped.reader().entries(0).unwrap();
        let e = e.iter().find(|e| e.kind == BlockKind::Events).unwrap();
        assert!(e.offset >= to as u64);
        mapped.chunk(0, e).unwrap();
    }
}

/// The resume of a file a reader maps goes on either way: Windows refuses the cut, so the torn end stays as a gap;
/// other systems cut it.
#[test]
fn a_mapped_file_with_gaps_in_its_layout_resumes() {
    let layout = layouts()[1];
    let mut w = begin(layout);
    let tape = w.sink().tape();
    write(&mut w, 0..3);
    let bytes = tape.to_vec().unwrap();
    let path = crate::pieces::scratch("gap_resume_mapped").join("tape.wwt");
    std::fs::write(&path, &bytes[..bytes.len() - 5]).unwrap();

    let mapped = MappedTape::open(&path).unwrap();
    let (mut w, resumed) = ww_tape_fs::writer::resume(&path, options(layout)).unwrap();
    assert_eq!(resumed.padded_to.is_some(), cfg!(windows));
    write(&mut w, 10..12);
    w.close().unwrap();
    drop(mapped);
    whole(&std::fs::read(&path).unwrap(), &[0, 1, 10, 11], "mapped");
}

/// Write records 500 to 502 and close.
fn finish<S: TapeSink<Error: core::fmt::Debug>>(mut w: TapeWriter<S>) {
    write(&mut w, 500..503);
    w.close().unwrap();
}

/// Damage in a piece that went on past a torn end, then crashed: a resume that takes it writes blocks a reader finds
/// and closes a piece that verifies, on a sink that cuts and on one that doesn't; a refused one leaves every byte.
#[test]
fn a_damaged_piece_with_a_pad_resumes_whole_or_is_left() {
    let mut x = 0x9e37_79b9_u64;
    let mut rand = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x % n as u64) as usize
    };
    for layout in layouts() {
        let mut w = begin(layout);
        let tape = w.sink().tape();
        fill(&mut w, 0, 1);
        let bytes = tape.to_vec().unwrap();
        let (mut w, _) = resume_refusing(&bytes[..bytes.len() - 9], layout).unwrap();
        fill(&mut w, 10, 1);
        let bytes = crashed(&w);
        let mut resumed = 0;
        for n in 0..300 {
            let mut bad = bytes[..bytes.len() - rand(200)].to_vec();
            for _ in 0..=rand(2) {
                let at = rand(bad.len());
                bad[at] ^= 1 << rand(8);
            }
            let what = format!("{layout:?}, mutation {n}");
            for refuses in [false, true] {
                let mut sink = MemSink::new();
                sink.write_all(&bad).unwrap();
                let tape = sink.tape();
                let done = if refuses {
                    TapeWriter::resume_on(Refusing(sink), options(layout))
                        .map(|(w, _)| finish(w))
                        .is_ok()
                } else {
                    TapeWriter::resume_on(sink, options(layout))
                        .map(|(w, _)| finish(w))
                        .is_ok()
                };
                let now = tape.to_vec().unwrap();
                if !done {
                    assert_eq!(now, bad, "{what}: left as it was");
                    continue;
                }
                resumed += 1;
                assert!(last_listed(&now, 3) == [500, 501, 502], "{what}");
                let r = TapeReader::open(&now[..]).unwrap();
                assert!(r.verify(0).unwrap().holds, "{what}: {refuses}");
            }
        }
        assert!(resumed > 20, "{layout:?}: {resumed} resumed");
    }
}
