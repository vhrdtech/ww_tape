//! Tracks ended for good ([PieceChain::end_tracks]): the next head marks their rows, and a later one leaves them out
//! once no piece of the chain needs them. What keeps a row, what a reader and a resume make of a row left out, and a
//! track defined again (TRACK-21).

use ww_tape::piece::{ENDED_HEAD_VERSION, TrackStart};
use ww_tape::{
    BlockKind, Definitions, Describe, FileBlocks, InputError, MemPieces, OwnerId, PieceChain,
    PieceStore, PieceTapes, Resumed, TapeReader, TrackId, TrackNum, WriteError,
};

use crate::chain_removal::{bytes_of, defs, linked, options, report};
use crate::pieces::{chunk, column};

pub(crate) const OWNER: OwnerId = OwnerId([0x45; 32]);

pub(crate) fn chain(mem: &MemPieces, tapes: PieceTapes) -> PieceChain<MemPieces> {
    PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(tapes)).unwrap()
}

pub(crate) fn resume(mem: &MemPieces, tapes: PieceTapes) -> (PieceChain<MemPieces>, Resumed) {
    PieceChain::resume_on(mem.clone(), OWNER, 0, options(tapes)).unwrap()
}

/// The identity of track `number` of [defs].
pub(crate) fn ident(number: u32) -> (TrackId, OwnerId) {
    let (id, owner) = defs().track_identity(TrackNum::new(number)).unwrap();
    (id, OwnerId(owner))
}

/// Chunk `k` of track `number`.
pub(crate) fn put<T: PieceStore>(
    c: &mut PieceChain<T>,
    defs: &Definitions,
    number: u32,
    k: u64,
) -> Result<(), WriteError<T::Error>> {
    let (h, b) = chunk(u64::from(number) - 1, k);
    c.write_chunk(defs, &h, &column(&b)).map(|_| ())
}

/// The rows of the newest head as (number, ended), and the ranges of ended numbers.
pub(crate) type Head = (Vec<(u32, bool)>, Vec<(u32, u32)>);

pub(crate) fn head_in(bytes: &[u8], i: usize) -> Head {
    let r = TapeReader::open(bytes).unwrap();
    let head = r.head(i).unwrap();
    assert!(head.error.is_none(), "{:?}", head.error);
    let rows: &[TrackStart] = head.head.as_ref().map_or(&[], |(_, rows)| rows);
    let ranges = head.ended.ranges().iter();
    (
        rows.iter()
            .map(|t| (t.track_number.get(), t.ended))
            .collect(),
        ranges.map(|r| (r.first.get(), r.last.get())).collect(),
    )
}

pub(crate) fn head_of(mem: &MemPieces, seq: u64) -> Head {
    head_in(&mem.get(&seq).unwrap().unwrap().to_vec().unwrap(), 0)
}

fn version_of(bytes: &[u8]) -> u8 {
    let mut blocks = FileBlocks::new(bytes);
    let b = blocks.next_block().unwrap().unwrap();
    assert_eq!(b.kind, BlockKind::PieceHead);
    b.bytes()[4]
}

fn is_ended<E>(r: &Result<(), WriteError<E>>, number: u32) -> bool {
    matches!(r, Err(WriteError::Input(InputError::TrackEnded { track })) if track.get() == number)
}

/// Tracks 1 to 3 write in piece 0; track 2 ends in piece 1, piece 2 marks it. Written up to piece 2.
pub(crate) fn story(mem: &MemPieces, tapes: PieceTapes) -> PieceChain<MemPieces> {
    let defs = defs();
    let mut c = chain(mem, tapes);
    for t in 1..=2 {
        put(&mut c, &defs, t, 0).unwrap();
    }
    c.cut_now(&defs).unwrap();
    put(&mut c, &defs, 3, 0).unwrap();
    assert_eq!(
        c.end_tracks(&[ident(2), ident(9)]).unwrap(),
        1,
        "9 has no row"
    );
    assert_eq!(c.end_tracks(&[ident(2)]).unwrap(), 0, "ended before");
    assert!(is_ended(&put(&mut c, &defs, 2, 1), 2));
    c.cut_now(&defs).unwrap();
    assert!(is_ended(&put(&mut c, &defs, 2, 1), 2));
    put(&mut c, &defs, 3, 1).unwrap();
    c
}

/// A row is marked at the next cut, stays while a piece with the track's data is kept, and goes at the first cut after
/// that piece is removed. Heads without a mark or a range keep their version byte.
#[test]
fn a_row_goes_once_no_piece_needs_it() {
    let defs = defs();
    let mem = MemPieces::new();
    let mut c = story(&mem, PieceTapes::Each);
    let marked = vec![(1, false), (2, true), (3, false)];
    assert_eq!(head_of(&mem, 1), (vec![(1, false), (2, false)], vec![]));
    assert_eq!(head_of(&mem, 2), (marked.clone(), vec![]));
    c.cut_now(&defs).unwrap();
    assert_eq!(
        head_of(&mem, 3),
        (marked.clone(), vec![]),
        "piece 0 is kept"
    );
    c.remove(&[0]).unwrap();
    c.cut_now(&defs).unwrap();
    assert_eq!(
        head_of(&mem, 4),
        (marked, vec![]),
        "piece 1 has its row unmarked"
    );
    c.remove(&[1]).unwrap();
    c.cut_now(&defs).unwrap();
    let left_out = (vec![(1, false), (3, false)], vec![(2, 2)]);
    assert_eq!(head_of(&mem, 5), left_out);
    assert!(
        is_ended(&put(&mut c, &defs, 2, 1), 2),
        "its number is taken"
    );
    put(&mut c, &defs, 1, 1).unwrap();
    c.cut_now(&defs).unwrap();
    assert_eq!(head_of(&mem, 6), left_out, "the ranges go on");
    c.close().unwrap();
    let versions: Vec<u8> = (2..=6)
        .map(|k| version_of(&mem.get(&k).unwrap().unwrap().to_vec().unwrap()))
        .collect();
    assert_eq!(versions, [ENDED_HEAD_VERSION; 5]);
    linked(&report(&bytes_of(&mem)));
    let bytes = bytes_of(&mem);
    let r = TapeReader::open(&bytes[..]).unwrap();
    for i in 0..r.pieces().len() {
        assert!(r.verify(i).unwrap().holds, "{i}");
    }
}

/// A chain that ends no track writes heads of the format's own version.
#[test]
fn a_chain_without_ended_tracks_writes_the_heads_of_before() {
    let defs = defs();
    let mem = MemPieces::new();
    let mut c = chain(&mem, PieceTapes::Each);
    put(&mut c, &defs, 1, 0).unwrap();
    c.cut_now(&defs).unwrap();
    c.close().unwrap();
    for k in 0..2 {
        let bytes = mem.get(&k).unwrap().unwrap().to_vec().unwrap();
        assert_eq!(version_of(&bytes), ww_tape::VERSION);
    }
}

/// A piece named as removed keeps the row until its delete is done, also while it is given out.
#[test]
fn a_piece_not_deleted_yet_keeps_the_row() {
    let defs = defs();
    let mut mem = MemPieces::new();
    let mut c = story(&mem, PieceTapes::Each);
    let has_row = |c: &PieceChain<MemPieces>, mem: &MemPieces| {
        head_of(mem, c.seq()).0.iter().any(|(n, _)| *n == 2)
    };
    c.name_removed(&[0, 1]).unwrap();
    c.cut_now(&defs).unwrap();
    assert!(has_row(&c, &mem), "named, not deleted");
    let d = c.take_deletable().unwrap();
    c.cut_now(&defs).unwrap();
    assert!(has_row(&c, &mem), "given out");
    c.deleted(d.delete_from(&mut mem));
    c.cut_now(&defs).unwrap();
    assert!(!has_row(&c, &mem), "deleted");
}

/// A piece deleted behind the chain's back counts as kept until a resume looks.
#[test]
fn a_piece_gone_behind_the_chains_back_counts_as_kept() {
    let defs = defs();
    let mut mem = MemPieces::new();
    let mut c = story(&mem, PieceTapes::Each);
    PieceStore::remove(&mut mem, &0).unwrap();
    PieceStore::remove(&mut mem, &1).unwrap();
    c.cut_now(&defs).unwrap();
    assert_eq!(head_of(&mem, 3).1, []);
    drop(c);
    let (mut c, _) = resume(&mem, PieceTapes::Each);
    c.cut_now(&defs).unwrap();
    assert_eq!(head_of(&mem, 4).1, [(2, 2)]);
}

/// A resume takes the marks and the ranges: the number is given to no track again, and the same identity defined again
/// is a new track with a new number.
#[test]
fn a_track_defined_again_is_a_new_one() {
    for tapes in [PieceTapes::Each, PieceTapes::One] {
        let mem = MemPieces::new();
        let c = story(&mem, tapes);
        drop(c);
        let (mut c, resumed) = resume(&mem, tapes);
        let numbers = resumed.numbers;
        let (id, owner) = ident(2);
        assert_eq!(numbers.track(id, owner.0), Some(TrackNum::new(2)));
        let defs = defs();
        assert!(is_ended(&put(&mut c, &defs, 2, 1), 2), "{tapes:?}");
        c.remove(&[0, 1]).unwrap();
        c.cut_now(&defs).unwrap();
        let last = |mem: &MemPieces| match tapes {
            PieceTapes::Each => head_of(mem, 3),
            PieceTapes::One => {
                let bytes = bytes_of(mem);
                let n = TapeReader::open(&bytes[..]).unwrap().pieces().len();
                head_in(&bytes, n - 1)
            }
        };
        assert_eq!(last(&mem).1, [(2, 2)], "{tapes:?}");
        drop(c);

        let (mut c, resumed) = resume(&mem, tapes);
        assert_eq!(resumed.numbers.track(id, owner.0), None);
        let mut again = Definitions::with_numbers(resumed.numbers);
        let number = define_again(&mut again, 2);
        assert_eq!(number.get(), 4, "1 to 3 are taken");
        let (mut h, b) = chunk(1, 0);
        h.track_number = number;
        c.write_chunk(&again, &h, &column(&b)).unwrap();
        c.close().unwrap();
        let bytes = bytes_of(&mem);
        let r = TapeReader::open(&bytes[..]).unwrap();
        for i in 0..r.pieces().len() {
            assert!(r.verify(i).unwrap().holds, "{tapes:?} {i}");
        }
    }
}

/// Define the clock and track `number` of [defs] in `defs`; the number the track gets.
pub(crate) fn define_again(defs: &mut Definitions, number: u32) -> TrackNum {
    use crate::definitions::{CLOCK, clock, hold, track};
    hold(defs, &[clock(CLOCK)]).unwrap();
    let Describe::Track(t) = track(number, CLOCK) else {
        panic!("a track")
    };
    defs.define_track(t.spec()).unwrap()
}

/// The call as an application makes it, and once more where the crash before the cut forgot it.
#[test]
fn an_end_before_a_crash_is_said_again() {
    let defs = defs();
    let mem = MemPieces::new();
    let mut chain = chain(&mem, PieceTapes::Each);
    for t in 1..=2 {
        put(&mut chain, &defs, t, 0).unwrap();
    }
    let (track, owner) = ident(2);
    // --8<-- [start:end]
    // the run is over: its track gets no data any more
    let ended = chain.end_tracks(&[(track, owner)]).unwrap();
    assert_eq!(ended, 1);
    // --8<-- [end:end]
    drop(chain);
    let (mut c, _) = resume(&mem, PieceTapes::Each);
    assert!(!c.writer().unwrap().is_ended(track, owner), "forgotten");
    put(&mut c, &defs, 2, 1).unwrap();
    assert_eq!(c.end_tracks(&[(track, owner)]).unwrap(), 1);
    c.cut_now(&defs).unwrap();
    // the resume went on in piece 1
    assert_eq!(head_of(&mem, 1), (vec![(1, false), (2, false)], vec![]));
    assert_eq!(head_of(&mem, 2), (vec![(1, false), (2, true)], vec![]));
}
