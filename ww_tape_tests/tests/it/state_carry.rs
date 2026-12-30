//! The plain state item a cut carries after a resume: the one in force at the cut, whether the piece resumed holds it
//! before its close or only a piece before it does, and never an older one (TRACK-5).

use ww_tape::{
    ChainOptions, ChainPiece, MemPieces, PieceChain, PieceTapes, Slot, TapeReader, TapeSink,
};

use crate::keyed::{PLAIN, defs};
use crate::keyed_carry::{OWNER, boundaries, flip, wide_options};

const BOTH: [PieceTapes; 2] = [PieceTapes::Each, PieceTapes::One];

fn options(tapes: PieceTapes) -> ChainOptions {
    ChainOptions {
        tapes,
        ..wide_options()
    }
}

fn create(tapes: PieceTapes) -> (MemPieces, PieceChain<MemPieces>) {
    let mem = MemPieces::new();
    let chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(tapes)).unwrap();
    (mem, chain)
}

fn resume(mem: &MemPieces, tapes: PieceTapes) -> PieceChain<MemPieces> {
    PieceChain::resume_on(mem.clone(), OWNER, 0, options(tapes))
        .unwrap()
        .0
}

fn put(chain: &mut PieceChain<MemPieces>, ticks: i64, item: &[u8]) {
    assert!(chain.put(&defs(), PLAIN, ticks, item).unwrap());
}

/// The last tape's key and bytes.
fn last_tape(mem: &MemPieces) -> (u64, Vec<u8>) {
    let tapes = (0..).map_while(|k| Some((k, mem.get(&k).unwrap()?)));
    let (key, tape) = tapes.last().unwrap();
    (key, tape.to_vec().unwrap())
}

/// The item of [PLAIN] a reader of the last piece alone finds.
fn carried(mem: &MemPieces) -> Option<Vec<u8>> {
    let (_, bytes) = last_tape(mem);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let last = r.pieces().len() - 1;
    let found = r.state_at(last, Slot::State { track: PLAIN }, u64::MAX);
    found.unwrap().item.map(|s| s.item)
}

/// How many state tracks the cut that ended the piece before the last left without an item.
fn unknown(pieces: &[ChainPiece<u64>]) -> usize {
    pieces[pieces.len() - 2].piece.states_unknown
}

/// An item put before a close, in the first piece or over the one a cut carried, is carried by the cut after the
/// resume, though the resume replays no block before the close.
#[test]
fn an_item_put_before_a_close_is_carried_after_the_resume() {
    for per in BOTH {
        for cut_first in [false, true] {
            let (mem, mut chain) = create(per);
            put(&mut chain, 1, b"idle");
            if cut_first {
                chain.cut_now(&defs()).unwrap();
            }
            put(&mut chain, 2, b"run");
            chain.close().unwrap();
            let mut chain = resume(&mem, per);
            chain.cut_now(&defs()).unwrap();
            let pieces = chain.close().unwrap();
            let what = format!("{per:?}, cut first: {cut_first}");
            assert_eq!(carried(&mem).as_deref(), Some(&b"run"[..]), "{what}");
            assert_eq!(unknown(&pieces), 0, "{what}");
        }
    }
}

/// An item put after the resume of a closed piece goes over the one before the close.
#[test]
fn an_item_put_after_a_resume_is_the_one_carried() {
    for per in BOTH {
        let (mem, mut chain) = create(per);
        put(&mut chain, 1, b"idle");
        chain.close().unwrap();
        let mut chain = resume(&mem, per);
        put(&mut chain, 2, b"run");
        chain.cut_now(&defs()).unwrap();
        chain.close().unwrap();
        assert_eq!(carried(&mem).as_deref(), Some(&b"run"[..]), "{per:?}");
    }
}

/// The newest record of the item, put before the close, damaged: the cut after the resume carries no older item as the
/// one in force, neither the piece's own nor that of the piece before, and counts the track.
#[test]
fn a_damaged_newest_item_brings_back_no_older_one() {
    for per in BOTH {
        let (mem, mut chain) = create(per);
        put(&mut chain, 1, b"idle");
        chain.cut_now(&defs()).unwrap();
        put(&mut chain, 2, b"run");
        chain.close().unwrap();
        let (key, bytes) = last_tape(&mem);
        let r = TapeReader::open(&bytes[..]).unwrap();
        let last = r.pieces().len() - 1;
        let found = r.state_at(last, Slot::State { track: PLAIN }, u64::MAX);
        let at = r.pieces()[last].start + found.unwrap().item.unwrap().offset;
        flip(&mem, key, at as usize + 33);
        let mut chain = resume(&mem, per);
        chain.cut_now(&defs()).unwrap();
        let pieces = chain.close().unwrap();
        assert_eq!(carried(&mem), None, "{per:?}");
        assert_eq!(unknown(&pieces), 1, "{per:?}");
    }
}

/// Two cuts whose new piece a crash left with its head alone: the next cut still carries the item, from two pieces
/// back.
#[test]
fn an_item_two_pieces_back_is_carried() {
    for per in BOTH {
        let (mem, mut chain) = create(per);
        put(&mut chain, 1, b"idle");
        for _ in 0..2 {
            chain.cut_now(&defs()).unwrap();
            drop(chain);
            let (key, tape) = last_tape(&mem);
            let r = TapeReader::open(&tape[..]).unwrap();
            let start = usize::try_from(r.pieces().last().unwrap().start).unwrap();
            let head = boundaries(&tape[start..])[1];
            let mut sink = mem.reopen(&key).unwrap().unwrap();
            sink.truncate((start + head) as u64).unwrap();
            drop(sink);
            chain = resume(&mem, per);
        }
        chain.cut_now(&defs()).unwrap();
        let pieces = chain.close().unwrap();
        assert_eq!(pieces.len(), 4, "{per:?}");
        assert_eq!(carried(&mem).as_deref(), Some(&b"idle"[..]), "{per:?}");
        assert_eq!(unknown(&pieces), 0, "{per:?}");
    }
}
