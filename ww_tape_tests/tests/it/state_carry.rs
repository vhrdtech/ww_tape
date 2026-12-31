//! The plain state item a cut carries after a resume: the one in force at the cut, whether the piece resumed holds it
//! before its close or only a piece before it does, and never an older one (TRACK-5).

use ww_tape::{
    ChainOptions, ChainPiece, MemPieces, PieceChain, PieceTapes, Slot, TapeReader, TapeSink,
};

use crate::keyed::{KEYED, PLAIN, defs};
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

pub(crate) fn put(chain: &mut PieceChain<MemPieces>, ticks: i64, item: &[u8]) {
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

/// Give `chain` record blocks until its piece `key` in `mem` holds `n` checkpoints; `block` numbers them.
pub(crate) fn to_checkpoint(
    chain: &mut PieceChain<MemPieces>,
    mem: &MemPieces,
    key: u64,
    block: &mut u64,
    n: usize,
) {
    let session = ww_tape::SessionTag::writable(0x6461_7461);
    while blocks_of(&piece_bytes(mem, key), ww_tape::BlockKind::Index).len() < n {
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
        to_checkpoint(&mut chain, &mem, 0, &mut block, 1);
        put(&mut chain, 2, b"run");
        to_checkpoint(&mut chain, &mem, 0, &mut block, 3);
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

/// The tests' definitions, [PLAIN] labeled `label`.
pub(crate) fn labeled(label: &'static str) -> ww_tape::Definitions {
    let mut defs = defs();
    let ww_tape::Describe::Track(t) = crate::definitions::state(PLAIN.get()) else {
        unreachable!("state() gives a track")
    };
    let renamed = ww_tape::Describe::Track(ww_tape::TrackDef { label, ..t });
    crate::definitions::hold(&mut defs, &[renamed]).unwrap();
    defs
}

/// A chain left unclosed: "idle", three checkpoints with "run" and a new label of the track between the first two, in
/// the first piece or after a cut that carries "idle".
fn unclosed(cut: bool) -> MemPieces {
    let mem = MemPieces::new();
    let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], checkpointed()).unwrap();
    let mut block = 0;
    put(&mut chain, 1, b"idle");
    chain.put_key(&defs(), KEYED, 1, b"/a", b"old").unwrap();
    if cut {
        chain.cut_now(&defs()).unwrap();
    }
    let key = u64::from(cut);
    to_checkpoint(&mut chain, &mem, key, &mut block, 1);
    chain.put_key(&defs(), KEYED, 2, b"/a", b"new").unwrap();
    assert!(chain.put(&labeled("renamed"), PLAIN, 2, b"run").unwrap());
    to_checkpoint(&mut chain, &mem, key, &mut block, 3);
    mem
}

/// The newest record in `slot` of the last piece of `mem`, and whether nothing newer can hide.
fn newest(mem: &MemPieces, slot: Slot) -> (Option<ww_tape::reader::StateItem>, bool) {
    let (_, bytes) = last_tape(mem);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let found = r.state_at(r.pieces().len() - 1, slot, u64::MAX).unwrap();
    let whole = found.is_whole();
    (found.item, whole)
}

/// The last piece of `mem` gives the item, the label and the key put last, or tells that a newer one may be lost.
pub(crate) fn tells(mem: &MemPieces, what: &str) {
    let (item, whole) = newest(mem, Slot::State { track: PLAIN });
    let new = item.is_some_and(|s| s.item == b"run");
    assert!(new || !whole, "an older item told as the newest: {what}");
    let (label, whole) = newest(mem, Slot::Track { number: PLAIN });
    let new = label.is_some_and(|s| is_renamed(&s.item));
    assert!(new || !whole, "an older label told as the newest: {what}");
    let (_, bytes) = last_tape(mem);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let keys = r
        .keys_at(r.pieces().len() - 1, KEYED, b"", u64::MAX)
        .unwrap();
    let new = keys
        .items
        .values()
        .any(|s| s.keyed().unwrap().value == Some(b"new"));
    assert!(
        new || !keys.is_whole(),
        "an older key told as whole: {what}"
    );
}

/// Whether the definition `item` is the one [labeled] "renamed".
fn is_renamed(item: &[u8]) -> bool {
    item.windows(7).any(|w| w == b"renamed")
}

/// Each block of an unclosed piece damaged in turn, alone and with the checkpoint that lists it: a reader never gives
/// an older item, definition or key without telling of the damage, also once the piece is resumed and closed. The cut after a resume carries the newest item or none, and the copies
/// a close writes are of the newest records, never of older ones. The older item and the older definition put again after the damage are written.
#[test]
fn a_damaged_block_of_an_unclosed_piece_brings_back_no_older_item() {
    const ITEM: Slot = Slot::State { track: PLAIN };
    const NAME: Slot = Slot::Track { number: PLAIN };
    let (mut kept, mut lost, mut refused, mut copies) = (0, 0, 0, 0);
    for (cut, unlisted) in [(false, false), (false, true), (true, false), (true, true)] {
        let mem = unclosed(cut);
        let (key, bytes) = last_tape(&mem);
        let checkpoints = blocks_of(&bytes, ww_tape::BlockKind::Index);
        let run = usize::try_from(newest(&mem, ITEM).0.unwrap().offset).unwrap();
        assert!(checkpoints[0] < run && run < checkpoints[1]);
        let end = bytes.len() as u64;
        let mut all = boundaries(&bytes);
        all.pop();
        for at in all {
            let what = format!("cut: {cut}, unlisted: {unlisted}, block at {at}, run at {run}");
            let damaged = || {
                let mem = unclosed(cut);
                flip(&mem, key, at + 33);
                let lists = checkpoints.iter().find(|c| **c > at);
                if let Some(c) = lists.filter(|_| unlisted) {
                    flip(&mem, key, c + 40);
                }
                mem
            };
            let mem = damaged();
            // a resume refuses a damaged piece head, and damage behind the newest checkpoint that reads
            let resumed = PieceChain::resume_on(mem.clone(), OWNER, 0, checkpointed());
            let Ok((mut chain, _)) = resumed else {
                refused += 1;
                continue;
            };
            tells(&mem, &format!("resumed, {what}"));
            {
                let mem = damaged();
                let (chain, _) =
                    PieceChain::resume_on(mem.clone(), OWNER, 0, checkpointed()).unwrap();
                chain.close().unwrap();
                tells(&mem, &format!("closed, {what}"));
                // damage before the newest item leaves it known
                let (item, whole) = newest(&mem, ITEM);
                let known = whole && item.is_some_and(|s| s.item == b"run");
                assert!(known || at >= run, "closed, {what}");
            }
            {
                let mem = damaged();
                // every first copy is due at the close
                let mut o = checkpointed();
                o.writer.near.copy_first = exact_units::Bytes::new(1);
                let (chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, o).unwrap();
                chain.close().unwrap();
                tells(&mem, &format!("closed with copies, {what}"));
                let copied = |slot| newest(&mem, slot).0.filter(|s| s.offset >= end);
                let item = copied(ITEM);
                assert!(item.as_ref().is_none_or(|s| s.item == b"run"), "{what}");
                let name = copied(NAME);
                let new = name.as_ref().is_none_or(|s| is_renamed(&s.item));
                assert!(new, "a copy of the older label: {what}");
                copies += usize::from(item.is_some() && name.is_some());
            }
            chain.cut_now(&defs()).unwrap();
            let pieces = chain.close().unwrap();
            if let Some(item) = carried(&mem) {
                assert_eq!(item, b"run", "{what}");
                assert_eq!(unknown(&pieces), 0, "{what}");
                kept += 1;
            } else {
                assert!(at >= run, "damage before the newest item: {what}");
                assert_eq!(unknown(&pieces), 1, "{what}");
                lost += 1;
            }

            let mem = damaged();
            let (mut chain, _) =
                PieceChain::resume_on(mem.clone(), OWNER, 0, checkpointed()).unwrap();
            assert!(chain.put(&defs(), PLAIN, 3, b"idle").unwrap(), "{what}");
            let (item, _) = newest(&mem, ITEM);
            assert_eq!(item.unwrap().item, b"idle", "{what}");
            let (name, _) = newest(&mem, NAME);
            let renamed = is_renamed(&name.unwrap().item);
            assert!(!renamed, "the label put last isn't the newest: {what}");
            chain.cut_now(&defs()).unwrap();
            let pieces = chain.close().unwrap();
            assert_eq!(carried(&mem).as_deref(), Some(&b"idle"[..]), "{what}");
            assert_eq!(unknown(&pieces), 0, "{what}");
        }
    }
    eprintln!("kept {kept}, lost {lost}, refused {refused}, with copies {copies}");
    assert!(kept > 0, "no damage left the item known");
    assert!(lost > 2, "no damage hid the item");
    assert!(copies > 0, "no close copied the newest records");
}
