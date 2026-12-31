//! A piece closed whole whose close record is lost afterwards, alone or with what lies before it: a resume goes on
//! behind its tail, nothing older is told as the newest, and a crash in the first append can be resumed again.

use ww_tape::index::STATE_TRACK_ID;
use ww_tape::piece::{TAIL_LEN, Tail};
use ww_tape::{
    BlockKind, MemPieces, MemSink, OwnerId, PieceChain, ResumeError, TapeReader, TapeSink,
    TapeWriter, WriteError,
};

use crate::keyed::{KEYED, PLAIN, defs};
use crate::keyed_carry::{blocks_of, boundaries, checkpointed, keyed_row, piece_bytes};
use crate::pieces::records;
use crate::resume::options;
use crate::state_carry::{labeled, put, tells, to_checkpoint};

const OWNER: OwnerId = OwnerId::NONE;

/// A piece closed `closes` times: "idle" with an older label and key, then "run" with newer ones and record blocks
/// after each.
pub(crate) fn closed(closes: usize) -> Vec<u8> {
    closed_by(OWNER, closes, b"idle")
}

/// [closed] of a chain of `owner`, its first item `first`.
fn closed_by(owner: OwnerId, closes: usize, first: &[u8]) -> Vec<u8> {
    let mem = MemPieces::new();
    let mut chain = PieceChain::create_on(mem.clone(), owner, 0, &[], checkpointed()).unwrap();
    let mut block = 0;
    put(&mut chain, 1, first);
    chain.put_key(&defs(), KEYED, 1, b"/a", b"old").unwrap();
    to_checkpoint(&mut chain, &mem, 0, &mut block, 1);
    for _ in 1..closes {
        chain.close().unwrap();
        chain = resume(&mem).unwrap();
        append(&mut chain, block);
        block += 1;
    }
    chain.put_key(&defs(), KEYED, 2, b"/a", b"new").unwrap();
    assert!(chain.put(&labeled("renamed"), PLAIN, 2, b"run").unwrap());
    append(&mut chain, block);
    chain.close().unwrap();
    piece_bytes(&mem, 0)
}

pub(crate) fn resume(
    mem: &MemPieces,
) -> Result<PieceChain<MemPieces>, WriteError<ww_tape::MemError>> {
    PieceChain::resume_on(mem.clone(), OWNER, 0, checkpointed()).map(|(chain, _)| chain)
}

/// Give `chain` record block `n`.
pub(crate) fn append(chain: &mut PieceChain<MemPieces>, n: u64) {
    let session = ww_tape::SessionTag::writable(0x6461_7461);
    let tick = 100 + i64::try_from(n).unwrap();
    let bytes = records(ww_tape::BlockId::new(session, n), tick);
    chain.adopt_block(&defs(), &bytes).unwrap();
}

/// The one piece `bytes`, unclosed as a crash leaves it.
pub(crate) fn pieces_of(bytes: &[u8]) -> MemPieces {
    let mem = MemPieces::new();
    let mut store = mem.clone();
    let mut sink = ww_tape::PieceStore::create(&mut store, &0).unwrap();
    sink.write_all(bytes).unwrap();
    mem
}

/// `bytes` with those from `at` to the tail overwritten by `fill`.
fn lost_from(bytes: &[u8], at: usize, fill: u8) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let tail = out.len() - TAIL_LEN;
    out[at..tail].fill(fill);
    out
}

/// The offsets of the blocks of data the index of the one piece in `bytes` lists.
fn listed(bytes: &[u8]) -> Vec<u64> {
    let r = TapeReader::open(bytes).unwrap();
    assert_eq!(r.pieces().len(), 1, "one piece");
    let entries = r.entries(0).unwrap();
    let data = entries.iter().filter(|e| e.track_id != STATE_TRACK_ID);
    data.map(|e| e.offset).collect()
}

/// `mem`, resumed over the damage from `at` on, written on and closed: every block of `before` is listed, the one
/// written after the damage too, and the damage is told.
fn reads_on(mem: &MemPieces, before: &[u64], at: usize, what: &str) {
    let bytes = piece_bytes(mem, 0);
    let found = listed(&bytes);
    let kept = before.iter().filter(|o| **o < at as u64);
    for o in kept {
        assert!(found.contains(o), "the block at {o} is lost: {what}");
    }
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert!(r.pieces()[0].is_closed(), "{what}");
    assert!(!r.verify(0).unwrap().holds, "no damage told: {what}");
    tells(mem, what);
}

/// The close lost alone, and with each stretch before it down to the first checkpoint: the resume keeps every byte,
/// goes on behind the tail, and the piece reads. So it does after a crash at any byte the resume and the first append
/// wrote.
fn gone_on_behind(closes: usize, fill: u8) {
    {
        let whole = closed(closes);
        let before = listed(&whole);
        let first = blocks_of(&whole, BlockKind::Index)[0];
        let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
        let starts: Vec<usize> = boundaries(&whole)
            .into_iter()
            .filter(|b| (first..=close).contains(b))
            .collect();
        assert!(starts.len() > 6, "the close, its index and data before it");
        for at in starts {
            let what = format!("{closes} closes, fill {fill}, lost from {at} of {close}");
            let damaged = lost_from(&whole, at, fill);
            let mem = pieces_of(&damaged);
            let mut chain = resume(&mem).unwrap_or_else(|e| panic!("{what}: {e}"));
            tells(&mem, &format!("resumed, {what}"));
            append(&mut chain, 500);
            chain.close().unwrap();
            let done = piece_bytes(&mem, 0);
            assert!(done.starts_with(&damaged), "a byte kept moved: {what}");
            reads_on(&mem, &before, at, &what);
            let new = *listed(&done).last().unwrap();
            assert!(new >= damaged.len() as u64, "{what}");

            // the crash: up to the end of the block appended
            let new = usize::try_from(new).unwrap();
            let end = new + ww_tape::block_len(&done[new..]).unwrap();
            for cut in damaged.len()..=end {
                let what = format!("cut at {cut}, {what}");
                let mem = pieces_of(&done[..cut]);
                let mut chain = resume(&mem).unwrap_or_else(|e| panic!("{what}: {e}"));
                append(&mut chain, 501);
                chain.close().unwrap();
                reads_on(&mem, &before, at, &what);
            }
        }
    }
}

/// The tail names where its close starts: lost alone, or with the end of the index before it, no record went with it, and
/// the next piece carries every key whole. So it does after a second one.
#[test]
fn a_close_lost_alone_leaves_the_keys_known() {
    for closes in [1, 2] {
        let whole = closed(closes);
        let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
        for (at, unknown) in [(close, 0), (close - 40, 0), (last_data(&whole), 1)] {
            for fill in [0, 0xA5] {
                for again in [false, true] {
                    let what = format!("{closes} closes, fill {fill}, lost from {at}, {again}");
                    let mut mem = pieces_of(&lost_from(&whole, at, fill));
                    let mut chain = resume(&mem).unwrap_or_else(|e| panic!("{what}: {e}"));
                    if again {
                        append(&mut chain, 400);
                        chain.close().unwrap();
                        let more = piece_bytes(&mem, 0);
                        let tail = Tail::read(&more[more.len() - TAIL_LEN..]).unwrap();
                        let close = usize::try_from(tail.close_offset).unwrap();
                        mem = pieces_of(&lost_from(&more, close, fill));
                        chain = resume(&mem).unwrap_or_else(|e| panic!("{what}: {e}"));
                    }
                    chain.cut_now(&defs()).unwrap();
                    let pieces = chain.close().unwrap();
                    assert_eq!(pieces[0].piece.keys_unknown, unknown, "{what}");
                    let row = keyed_row(&piece_bytes(&mem, pieces[1].tape));
                    assert_eq!(row.is_some_and(|r| r.keys_carried), unknown == 0, "{what}");
                }
            }
        }
    }
}

/// The same in a later piece whose head says that a piece before it met bytes that may hold keys, read without that
/// piece: the tracks of the head's rows are none of those doubted.
#[test]
fn a_close_lost_behind_a_marked_head_leaves_the_keys_known() {
    let whole = closed(1);
    let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
    let mem = pieces_of(&lost_from(&whole, close, 0));
    let mut chain = resume(&mem).unwrap();
    chain.cut_now(&defs()).unwrap();
    append(&mut chain, 400);
    let pieces = chain.close().unwrap();
    let second = piece_bytes(&mem, pieces[1].tape);
    let r = TapeReader::open(&second[..]).unwrap();
    let marked = |r: &TapeReader<&[u8]>| r.head(0).unwrap().head.as_ref().unwrap().0;
    assert!(marked(&r).unlisted_keys_unknown);

    let close = *blocks_of(&second, BlockKind::Close).last().unwrap();
    let mem = pieces_of(&lost_from(&second, close, 0));
    let mut chain = resume(&mem).unwrap();
    chain.cut_now(&defs()).unwrap();
    let pieces = chain.close().unwrap();
    assert_eq!(pieces[0].piece.keys_unknown, 0);
    let third = piece_bytes(&mem, pieces[1].tape);
    assert!(keyed_row(&third).unwrap().keys_carried);
}

/// Where the last block of data of the one piece in `bytes` starts.
fn last_data(bytes: &[u8]) -> usize {
    usize::try_from(*listed(bytes).last().unwrap()).unwrap()
}

/// A key put after the last block of data and lost with the close behind it: no block of data is missing, and the keys
/// are unknown all the same.
#[test]
fn a_put_lost_with_the_close_leaves_the_keys_unknown() {
    let mem = pieces_of(&closed(1));
    let mut chain = resume(&mem).unwrap();
    append(&mut chain, 400);
    chain.put_key(&defs(), KEYED, 3, b"/a", b"newest").unwrap();
    chain.close().unwrap();
    let whole = piece_bytes(&mem, 0);
    let put = *blocks_of(&whole, BlockKind::KeyedPuts).last().unwrap();
    assert!(put > last_data(&whole), "the put is the last record");
    let from = |at: &usize| (put..whole.len() - TAIL_LEN).contains(at);
    for at in boundaries(&whole).into_iter().filter(from) {
        let mem = pieces_of(&lost_from(&whole, at, 0));
        let mut chain = resume(&mem).unwrap();
        chain.cut_now(&defs()).unwrap();
        let unknown = chain.close().unwrap()[0].piece.keys_unknown;
        let block = ww_tape::Block::read(&whole[at..]).unwrap();
        // an index lost from its first byte on can't be told from a put
        let is_close = block.kind == BlockKind::Close;
        assert_eq!(
            unknown,
            usize::from(!is_close),
            "lost from {:?}",
            block.kind
        );
    }
}

#[test]
fn a_lost_close_is_gone_on_behind() {
    gone_on_behind(1, 0xa5);
}

#[test]
fn a_blank_close_is_gone_on_behind() {
    gone_on_behind(1, 0);
}

#[test]
fn a_lost_second_close_is_gone_on_behind() {
    gone_on_behind(2, 0xa5);
}

#[test]
fn a_blank_second_close_is_gone_on_behind() {
    gone_on_behind(2, 0);
}

/// A tape carried whole in an item, the block holding it damaged and the close lost with it: neither the carried tape's
/// tail nor its blocks are taken for the piece's.
#[test]
fn a_tape_carried_in_a_lost_item_is_not_taken() {
    let other = closed_by(OwnerId([7; 32]), 1, b"carried");
    // the piece as it was before the item is put
    let copy = piece_bytes(&unclosed(), 0);
    for inner in [other, copy] {
        carried_in_a_lost_item(&inner);
    }
}

/// The piece of [closed], not closed yet.
fn unclosed() -> MemPieces {
    let mem = MemPieces::new();
    let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], checkpointed()).unwrap();
    let mut block = 0;
    put(&mut chain, 1, b"idle");
    chain.put_key(&defs(), KEYED, 1, b"/a", b"new").unwrap();
    chain.put(&labeled("renamed"), PLAIN, 2, b"run").unwrap();
    to_checkpoint(&mut chain, &mem, 0, &mut block, 1);
    mem
}

/// [a_tape_carried_in_a_lost_item_is_not_taken] with the tape `inner`.
fn carried_in_a_lost_item(inner: &[u8]) {
    let mem = unclosed();
    let mut chain = resume(&mem).unwrap();
    put(&mut chain, 3, inner);
    chain.close().unwrap();
    let whole = piece_bytes(&mem, 0);
    let before = listed(&whole);
    // the copy is what the piece itself starts with
    let at = whole
        .windows(inner.len())
        .rposition(|w| w == inner)
        .unwrap();
    let block = boundaries(&whole).into_iter().rfind(|b| *b < at).unwrap();
    // the item's block and all after it, but for the carried tape
    let mut damaged = lost_from(&whole, at + inner.len(), 0xa5);
    damaged[block..at].fill(0xa5);
    let mem = pieces_of(&damaged);
    let mut chain = resume(&mem).unwrap();
    append(&mut chain, 500);
    chain.close().unwrap();
    let done = piece_bytes(&mem, 0);
    let found = listed(&done);
    let carried = |o: &u64| (block as u64..damaged.len() as u64).contains(o);
    assert!(
        !found.iter().any(carried),
        "a carried block is listed: {found:?}"
    );
    assert_eq!(found.len(), before.len() + 1);
    tells(&mem, "a tape carried");

    // the carried tape last, the piece's own tail lost too
    let end = at + inner.len();
    assert!(
        refuses(&damaged[..end]),
        "a carried tape's tail ends the piece"
    );
}

/// With the close alone lost, no record can have lain there: what is known stays known.
#[test]
fn a_close_lost_alone_leaves_nothing_unknown() {
    let whole = closed(1);
    let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
    let mem = pieces_of(&lost_from(&whole, close, 0xa5));
    let mut chain = resume(&mem).unwrap();
    append(&mut chain, 500);
    chain.cut_now(&defs()).unwrap();
    let pieces = chain.close().unwrap();
    assert_eq!(pieces[pieces.len() - 2].piece.states_unknown, 0);
    let r = TapeReader::open(&whole[..]).unwrap();
    let slot = ww_tape::Slot::State { track: PLAIN };
    assert_eq!(
        r.state_at(0, slot, u64::MAX).unwrap().item.unwrap().item,
        b"run"
    );
    let first = piece_bytes(&mem, 0);
    let found = TapeReader::open(&first[..])
        .unwrap()
        .state_at(0, slot, u64::MAX)
        .unwrap();
    assert!(found.is_whole());
    assert_eq!(found.item.unwrap().item, b"run");
}

/// Whether a resume of `bytes` as a piece of its own is refused, no byte changed.
fn refuses(bytes: &[u8]) -> bool {
    let mut sink = MemSink::new();
    sink.write_all(bytes).unwrap();
    let tape = sink.tape();
    let refused = matches!(
        TapeWriter::resume_on(sink, options(1)),
        Err(WriteError::Resume(
            ResumeError::GoodBlockAfterCut { .. } | ResumeError::Damaged { .. }
        ))
    );
    assert_eq!(
        tape.to_vec().unwrap(),
        bytes,
        "a refused resume writes nothing"
    );
    refused
}

/// A tail that isn't this piece's own end is not taken for it: an older close's with an append behind it whose head
/// is lost too and no index block behind it, and one of another piece, of this piece at another place, or with a flipped
/// bit.
#[test]
fn a_tail_that_isnt_the_end_is_not_passed() {
    let twice = closed(2);
    let closes = blocks_of(&twice, BlockKind::Close);
    let tails = blocks_of(&twice, BlockKind::Tail);
    let mut older = twice.clone();
    older[closes[0]..tails[0]].fill(0xa5);
    let head = tails[0] + TAIL_LEN;
    older[head..head + 8].fill(0xa5);
    // up to the first index block behind the older close
    let index = blocks_of(&twice, BlockKind::Index);
    let index = *index.iter().find(|at| **at > head).unwrap();
    assert!(refuses(&older[..index]), "an older close's tail");

    let whole = closed(1);
    let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
    let damaged = lost_from(&whole, close, 0xa5);
    let tail = damaged.len() - TAIL_LEN;
    let other = closed_by(OwnerId([7; 32]), 1, b"idle");
    assert_eq!(other.len(), damaged.len());
    let mut foreign = damaged.clone();
    foreign[tail..].copy_from_slice(&other[tail..]);
    assert!(refuses(&foreign), "another piece's tail");
    let mut moved = damaged.clone();
    moved.splice(tail..tail, [0xa5; 8]);
    assert!(refuses(&moved), "a tail at another place");
    let mut flipped = damaged;
    flipped[tail + 40] ^= 1;
    assert!(refuses(&flipped), "a tail whose check fails");
}

/// The second of two pieces in one tape loses its close, or its final index too: the chain goes on in it.
#[test]
fn a_lost_close_of_a_later_piece_in_one_tape_is_gone_on_behind() {
    let options = || ww_tape::ChainOptions {
        tapes: ww_tape::PieceTapes::One,
        ..checkpointed()
    };
    let mem = MemPieces::new();
    let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options()).unwrap();
    put(&mut chain, 1, b"idle");
    append(&mut chain, 0);
    chain.cut_now(&defs()).unwrap();
    append(&mut chain, 1);
    assert!(chain.put(&labeled("renamed"), PLAIN, 2, b"run").unwrap());
    append(&mut chain, 2);
    chain.close().unwrap();
    let whole = piece_bytes(&mem, 0);
    let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
    let index = *blocks_of(&whole, BlockKind::Index).last().unwrap();
    for at in [close, index] {
        let damaged = lost_from(&whole, at, 0xa5);
        let mem = pieces_of(&damaged);
        let (mut chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, options()).unwrap();
        append(&mut chain, 3);
        chain.close().unwrap();
        let done = piece_bytes(&mem, 0);
        assert!(done.starts_with(&damaged), "lost from {at}");
        let r = TapeReader::open(&done[..]).unwrap();
        assert_eq!(r.pieces().len(), 2, "lost from {at}");
        let entries = r.entries(1).unwrap();
        let data = entries.iter().filter(|e| e.track_id != STATE_TRACK_ID);
        assert_eq!(data.count(), 3, "lost from {at}");
        let slot = ww_tape::Slot::State { track: PLAIN };
        let item = r.state_at(1, slot, u64::MAX).unwrap();
        let run = item.item.as_ref().is_some_and(|s| s.item == b"run");
        assert!(run || !item.is_whole(), "lost from {at}");
        assert!(r.verify(0).unwrap().holds, "the piece before is whole");
    }
}

/// A layout with gaps, whose scan passes the damage and takes the tail itself.
#[test]
fn a_lost_close_in_a_layout_with_gaps_is_gone_on_behind() {
    let mut options = options(0);
    options.layout = ww_tape::Layout::UNALIGNED.on_sd_card();
    let mut w = TapeWriter::create_on(MemSink::new(), options.sync);
    w.set_layout(options.layout).unwrap();
    w.set_producer(&options.producer);
    w.set_index_policy(options.index).unwrap();
    w.begin_piece(&crate::resume::head(), &[]).unwrap();
    crate::reclose::write(&mut w, 0..20);
    let whole = crate::reclose::close(w);
    let close = *blocks_of(&whole, BlockKind::Close).last().unwrap();
    let index = *blocks_of(&whole, BlockKind::Index).last().unwrap();
    for at in [close, index] {
        for fill in [0xa5, 0] {
            let damaged = lost_from(&whole, at, fill);
            let mut bytes = damaged.clone();
            // resumed, written on and dropped, then resumed again and closed
            for (tick, end) in [(20, false), (21, true)] {
                let mut sink = MemSink::new();
                sink.write_all(&bytes).unwrap();
                let tape = sink.tape();
                let (mut w, _) = TapeWriter::resume_on(sink, options.clone())
                    .unwrap_or_else(|e| panic!("lost from {at}, fill {fill}, tick {tick}: {e}"));
                crate::reclose::write(&mut w, [tick]);
                if end {
                    w.close().unwrap();
                }
                bytes = tape.to_vec().unwrap();
            }
            assert!(bytes.starts_with(&damaged));
            assert_eq!(listed(&bytes).len(), 22, "lost from {at}, fill {fill}");
        }
    }
}
