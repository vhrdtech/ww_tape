//! The plain state item a cut carries after a resume: the one in force at the cut, whether the piece resumed holds it
//! before its close or only a piece before it does, and never an older one (TRACK-5).

use ww_tape::{
    ChainOptions, ChainPiece, MemPieces, PieceChain, PieceTapes, Slot, TapeReader, TapeSink,
};

use crate::keyed::{PLAIN, defs};
use crate::keyed_carry::{
    OWNER, blocks_of, boundaries, checkpointed, flip, piece_bytes, wide_options,
};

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

/// The final index damaged with a block between an older item and the newest, which then lies where no scan reaches:
/// the cut after the resume carries neither, and counts the track.
#[test]
fn an_item_past_a_damaged_index_brings_back_no_older_one() {
    for per in BOTH {
        let (mem, mut chain) = create(per);
        put(&mut chain, 1, b"idle");
        put(&mut chain, 2, b"mid");
        put(&mut chain, 3, b"run");
        chain.close().unwrap();
        let (key, bytes) = last_tape(&mem);
        let r = TapeReader::open(&bytes[..]).unwrap();
        let close = r.pieces()[0].close.as_ref().unwrap().0;
        let of_track = |s: &ww_tape::index::StateEntry| s.slot == Slot::State { track: PLAIN };
        let puts = r.state_entries(0).unwrap();
        let mid = puts.iter().filter(|(_, s)| of_track(s)).nth(1).unwrap().0;
        flip(&mem, key, close.final_index.unwrap() as usize + 40);
        flip(&mem, key, mid.offset as usize + 33);
        let mut chain = resume(&mem, per);
        chain.cut_now(&defs()).unwrap();
        let pieces = chain.close().unwrap();
        assert_eq!(carried(&mem), None, "{per:?}");
        assert_eq!(unknown(&pieces), 1, "{per:?}");
    }
}

/// Give `chain` record blocks until its first piece in `mem` holds `n` checkpoints; `block` numbers them.
fn to_checkpoint(chain: &mut PieceChain<MemPieces>, mem: &MemPieces, block: &mut u64, n: usize) {
    let session = ww_tape::SessionTag::writable(0x6461_7461);
    while blocks_of(&piece_bytes(mem, 0), ww_tape::BlockKind::Index).len() < n {
        let tick = 100 + i64::try_from(*block).unwrap();
        let bytes = crate::pieces::records(ww_tape::BlockId::new(session, *block), tick);
        chain.adopt_block(&defs(), &bytes).unwrap();
        *block += 1;
        assert!(*block < 1000, "a checkpoint every 1 KiB");
    }
}

/// An unclosed piece with two older checkpoints damaged, the newest item between them: the resume goes on from the
/// blocks it finds, and its cut carries the newest item, also with a block between the two items damaged.
#[test]
fn an_item_between_damaged_checkpoints_brings_back_no_older_one() {
    for damaged in [false, true] {
        let mem = MemPieces::new();
        let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], checkpointed()).unwrap();
        let mut block = 0;
        put(&mut chain, 1, b"idle");
        to_checkpoint(&mut chain, &mem, &mut block, 1);
        put(&mut chain, 2, b"run");
        to_checkpoint(&mut chain, &mem, &mut block, 3);
        drop(chain);
        let bytes = piece_bytes(&mem, 0);
        let at = blocks_of(&bytes, ww_tape::BlockKind::Index);
        flip(&mem, 0, at[0] + 40);
        flip(&mem, 0, at[1] + 40);
        if damaged {
            let before = boundaries(&bytes).into_iter().rfind(|b| *b < at[0]);
            flip(&mem, 0, before.unwrap() + 40);
        }
        let (mut chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, checkpointed()).unwrap();
        chain.cut_now(&defs()).unwrap();
        let pieces = chain.close().unwrap();
        assert_eq!(
            carried(&mem).as_deref(),
            Some(&b"run"[..]),
            "a block damaged: {damaged}"
        );
        assert_eq!(unknown(&pieces), 0, "a block damaged: {damaged}");
    }
}
