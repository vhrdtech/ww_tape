//! Holes of removed pieces, a row each ([RemovedHole]): what a removal writes and what a crash leaves at any step of
//! it, pieces named for the next cut and deleted by another thread, and tapes in a hole that are not the pieces
//! removed.

use std::fmt::Write;

use crate::chain_removal::{bytes_of, defs, linked, options, report, write};
use crate::pieces_left::seqs;
use ww_tape::piece::{ChainLink, ContentHash, HOLE_CLOSE_VERSION, PieceHead, PieceId, PieceIdent};
use ww_tape::sink::TapeSink;
use ww_tape::{
    BlockKind, FileBlocks, InputError, MemPieces, MemSink, OwnerId, PieceChain, PieceStore,
    PieceTapes, RemovedHole, RemovedRefusal, SessionTag, SyncPolicy, TapeReader, TapeWriter,
    WriteError,
};
use ww_tape_mux::{MuxOptions, TapeMux};

const OWNER: OwnerId = OwnerId([0x48; 32]);

/// A chain in memory writing piece `at`, the pieces before it closed.
fn chain_at(mem: &MemPieces, at: u64) -> PieceChain<MemPieces> {
    let mut c =
        PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(PieceTapes::Each)).unwrap();
    write(&mut c, &defs(), 0, at * 2 + 1);
    assert_eq!(c.seq(), at);
    c
}

fn resume(mem: &MemPieces) -> PieceChain<MemPieces> {
    PieceChain::resume_on(mem.clone(), OWNER, 0, options(PieceTapes::Each))
        .unwrap()
        .0
}

/// The holes as first and last piece.
fn spans(holes: &[RemovedHole]) -> Vec<(u64, u64)> {
    holes.iter().map(|h| (h.first, h.last)).collect()
}

/// The bytes of every piece, by key.
fn snapshot(mem: &MemPieces) -> Vec<(u64, Vec<u8>)> {
    mem.keys()
        .unwrap()
        .into_iter()
        .map(|k| (k, mem.get(&k).unwrap().unwrap().to_vec().unwrap()))
        .collect()
}

/// A store holding `pieces`, ascending, the last one unclosed: what a crash leaves.
fn store_of<'p>(pieces: impl IntoIterator<Item = (u64, &'p [u8])>) -> MemPieces {
    let mut mem = MemPieces::new();
    let mut open: Option<MemSink> = None;
    for (key, bytes) in pieces {
        if let Some(mut sink) = open.replace(put(&mut mem, key, bytes)) {
            sink.close().unwrap();
        }
    }
    mem
}

fn put(mem: &mut MemPieces, key: u64, bytes: &[u8]) -> MemSink {
    let mut sink = PieceStore::create(mem, &key).unwrap();
    sink.write_all(bytes).unwrap();
    sink.sync().unwrap();
    sink
}

/// The version bytes of the close records of `piece`.
fn close_versions(piece: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut blocks = FileBlocks::new(piece);
    while let Some(b) = blocks.next_block() {
        let b = b.unwrap();
        if b.kind == BlockKind::Close {
            out.push(b.bytes()[4]);
        }
    }
    out
}

/// A run of removed pieces takes one row, however long; a single piece alone keeps the close as it was.
#[test]
fn a_run_of_removed_pieces_takes_one_row() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 9);
    c.remove(&[2]).unwrap();
    assert_eq!(spans(c.writer().unwrap().removed()), [(2, 2)]);
    let last = |mem: &MemPieces| mem.get(&9).unwrap().unwrap().to_vec().unwrap();
    assert!(!close_versions(&last(&mem)).contains(&HOLE_CLOSE_VERSION));
    c.remove(&[4, 5, 6, 8]).unwrap();
    assert_eq!(spans(c.holes()), [(2, 2), (4, 6), (8, 8)]);
    assert_eq!(
        close_versions(&last(&mem)).last(),
        Some(&HOLE_CLOSE_VERSION)
    );
    // piece 3 lies between two holes: with it gone they are one
    c.remove(&[3]).unwrap();
    assert_eq!(spans(c.holes()), [(2, 6), (8, 8)]);
    write(&mut c, &defs(), 19, 21);
    c.remove(&[9]).unwrap();
    assert_eq!(spans(c.holes()), [(2, 6), (8, 9)]);
    // the close that held every row went with piece 9: the piece written names them again
    assert_eq!(
        spans(c.writer().unwrap().removed()),
        [(2, 6), (8, 8), (9, 9)]
    );
    c.close().unwrap();
    let r = report(&bytes_of(&mem));
    linked(&r);
    assert!(r.is_whole(), "{r:?}");
    assert_eq!(
        r.links,
        [
            ChainLink::Linked,
            ChainLink::Removed { pieces: 5 },
            ChainLink::Removed { pieces: 2 }
        ]
    );
    let mut c = resume(&mem);
    assert_eq!(spans(c.holes()), [(2, 6), (8, 8), (9, 9)]);
    // the oldest pieces gone: the holes among them are no holes any more
    c.remove(&[0, 1]).unwrap();
    write(&mut c, &defs(), 21, 25);
    let closed = seqs(c.closed());
    c.remove(&closed[..1]).unwrap();
    assert_eq!(c.holes(), []);
}

/// A crash at every byte the removal writes and after every delete: each piece kept is there and in the chain, the
/// pieces removed are closed ones still or known as left, and the next removal ends the work.
#[test]
fn a_crash_at_any_step_of_a_removal_loses_no_kept_piece() {
    let gone = [1, 2, 3, 5, 6];
    let kept = [0, 4, 7];
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 8);
    let before = snapshot(&mem);
    c.remove(&gone).unwrap();
    let after = mem.get(&8).unwrap().unwrap().to_vec().unwrap();
    let old = before.last().unwrap().1.len();
    drop(c);

    // torn while the rows are written: no tape is deleted yet
    let closed_pieces = &before[..8];
    for len in old..=after.len() {
        let mem = store_of(
            closed_pieces
                .iter()
                .map(|(k, b)| (*k, &b[..]))
                .chain([(8, &after[..len])]),
        );
        let mut c = resume(&mem);
        let (closed, left) = (seqs(c.closed()), seqs(c.left()));
        if left.is_empty() {
            assert_eq!(closed, [0, 1, 2, 3, 4, 5, 6, 7], "at {len}");
        } else {
            assert_eq!((&closed[..], &left[..]), (&kept[..], &gone[..]), "at {len}");
        }
        assert_eq!(c.unproven(), [], "at {len}");
        assert!(len < after.len() || !left.is_empty(), "the rows are there");
        c.remove(if left.is_empty() { &gone } else { &[] }).unwrap();
        c.close().unwrap();
        assert_eq!(mem.keys().unwrap(), [0, 4, 7, 8]);
        let r = report(&bytes_of(&mem));
        assert!(r.is_whole(), "at {len} of {old}..{}: {r:?}", after.len());
    }

    // after each delete, oldest first
    for deleted in 0..=gone.len() {
        let mem = store_of(
            closed_pieces
                .iter()
                .filter(|(k, _)| !gone[..deleted].contains(k))
                .map(|(k, b)| (*k, &b[..]))
                .chain([(8, &after[..])]),
        );
        let read = report(&bytes_of(&mem));
        linked(&read);
        assert!(read.is_whole(), "{deleted} deleted: {read:?}");
        let mut c = resume(&mem);
        assert_eq!(seqs(c.closed()), kept, "{deleted} deleted");
        assert_eq!(seqs(c.left()), gone[deleted..], "{deleted} deleted");
        assert_eq!(c.unproven(), []);
        assert!(c.remove(&[]).unwrap().is_none());
        c.close().unwrap();
        assert_eq!(mem.keys().unwrap(), [0, 4, 7, 8]);
        assert!(report(&bytes_of(&mem)).is_whole());
    }
}

/// Pieces named for the next cut: nothing is given out before the cut's close is written, then another thread deletes
/// them. A crash after each of its deletes leaves the rest known.
#[test]
fn pieces_named_for_the_next_cut_are_deleted_by_another_thread() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 7);
    let open = mem.get(&7).unwrap().unwrap().to_vec().unwrap();
    // --8<-- [start:name]
    // pieces 1 to 3 and 5 named: no close is written for it, and nothing may be deleted yet
    c.name_removed(&[1, 2, 3, 5]).unwrap();
    assert!(c.take_deletable().is_none());
    // --8<-- [end:name]
    assert_eq!(mem.get(&7).unwrap().unwrap().to_vec().unwrap(), open);
    assert_eq!(seqs(c.closed()), [0, 4, 6]);
    // a crash before the cut: every piece is in the chain again
    let back = store_of(snapshot(&mem).iter().map(|(k, b)| (*k, &b[..])));
    assert_eq!(seqs(resume(&back).closed()), [0, 1, 2, 3, 4, 5, 6]);

    write(&mut c, &defs(), 15, 17);
    assert_eq!(c.seq(), 8);
    let at_cut = snapshot(&mem);
    // --8<-- [start:delete]
    // the cut's close holds the rows: the pieces may go, on a thread of their own
    let deletable = c.take_deletable().expect("a cut came after the naming");
    let mut store = mem.clone();
    let deleted = std::thread::spawn(move || deletable.delete_from(&mut store))
        .join()
        .unwrap();
    c.deleted(deleted);
    // --8<-- [end:delete]
    assert_eq!(mem.keys().unwrap(), [0, 4, 6, 7, 8]);
    assert!(c.take_deletable().is_none());
    assert_eq!(spans(c.holes()), [(1, 3), (5, 5)]);
    c.close().unwrap();
    let r = report(&bytes_of(&mem));
    assert!(r.is_whole(), "{r:?}");

    let gone = [1, 2, 3, 5];
    for n in 0..=gone.len() {
        let mem = store_of(
            at_cut
                .iter()
                .filter(|(k, _)| !gone[..n].contains(k))
                .map(|(k, b)| (*k, &b[..])),
        );
        let mut c = resume(&mem);
        assert_eq!(seqs(c.closed()), [0, 4, 6, 7], "{n} deleted");
        assert_eq!(seqs(c.left()), gone[n..], "{n} deleted");
        c.remove(&[]).unwrap();
        assert_eq!(mem.keys().unwrap(), [0, 4, 6, 7, 8]);
    }
}

/// While pieces are handed out, a hole they touch keeps its own row: a crash then still knows each of them by the
/// last piece of its row. A delete that fails there comes back as left.
#[test]
fn a_hole_whose_pieces_are_being_deleted_is_not_joined() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 7);
    c.name_removed(&[1, 2]).unwrap();
    write(&mut c, &defs(), 15, 17);
    let out = c.take_deletable().unwrap();
    c.remove(&[3, 4]).unwrap();
    assert_eq!(spans(c.holes()), [(1, 2), (3, 4)]);
    // a crash now, with pieces 1 and 2 there though 3 and 4 are gone
    let crashed = store_of(snapshot(&mem).iter().map(|(k, b)| (*k, &b[..])));
    let r = resume(&crashed);
    assert_eq!((seqs(r.left()), r.unproven()), (vec![1, 2], &[][..]));

    let mut first = true;
    let done = out.delete_with(|key| {
        if !core::mem::take(&mut first) {
            return Err("the disk says no");
        }
        mem.clone().remove(key).map(drop).map_err(|_e| "no tape")
    });
    assert_eq!(done.gone(), [1]);
    assert_eq!(done.left().map(|l| l.error), Some("the disk says no"));
    c.deleted(done);
    assert_eq!(seqs(c.left()), [2]);
    c.remove(&[]).unwrap();
    c.remove(&[5]).unwrap();
    assert_eq!(spans(c.holes()), [(1, 5)]);
    c.close().unwrap();
    assert!(report(&bytes_of(&mem)).is_whole());
}

/// A piece named for the next cut and then removed at once: the piece is closed for it, and its tape goes.
#[test]
fn a_removal_of_pieces_named_before_does_not_wait_for_the_cut() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 8);
    c.name_removed(&[1, 2, 3, 5]).unwrap();
    // piece 1 lies before 2 in its hole and goes with it: alone it would be linked to no row after a crash
    c.remove(&[2]).unwrap();
    assert_eq!(mem.keys().unwrap(), [0, 3, 4, 5, 6, 7, 8]);
    let crashed = store_of(snapshot(&mem).iter().map(|(k, b)| (*k, &b[..])));
    let r = resume(&crashed);
    assert_eq!((seqs(r.left()), r.unproven()), (vec![3, 5], &[][..]));
    assert_eq!(seqs(c.take_deletable().unwrap().pieces()), [3, 5]);
}

/// A piece that names a hole removed together with the piece before that hole: until both are deleted a crash finds the
/// first one in the chain again, so the hole is named elsewhere before.
#[test]
fn a_hole_named_by_a_removed_piece_is_named_again() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 2);
    c.name_removed(&[1]).unwrap();
    write(&mut c, &defs(), 5, 7);
    c.name_removed(&[0, 2]).unwrap();
    write(&mut c, &defs(), 7, 9);
    assert_eq!(c.seq(), 4);
    let all = snapshot(&mem);
    for n in 0..=3 {
        let crashed = store_of(all[n..].iter().map(|(k, b)| (*k, &b[..])));
        assert!(n == 0 || report(&bytes_of(&crashed)).head_cut);
        let mut c = resume(&crashed);
        assert_eq!(c.unproven(), [], "{n} deleted");
        c.remove(&[]).unwrap();
        c.close().unwrap();
        linked(&report(&bytes_of(&crashed)));
    }
}

/// The oldest piece given out to delete, and a crash with it still there though the pieces after it are gone: those
/// have rows, as behind a piece that stays.
#[test]
fn pieces_after_an_undeleted_first_piece_are_named() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 5);
    c.name_removed(&[0]).unwrap();
    write(&mut c, &defs(), 11, 13);
    let out = c.take_deletable().unwrap();
    c.remove(&[1, 2]).unwrap();
    assert_eq!(mem.keys().unwrap(), [0, 3, 4, 5, 6]);
    let crashed = store_of(snapshot(&mem).iter().map(|(k, b)| (*k, &b[..])));
    assert!(report(&bytes_of(&crashed)).is_whole());
    assert_eq!(seqs(resume(&crashed).closed()), [0, 3, 4, 5]);
    // once it is gone the chain is cut at its front, and holds no hole
    c.deleted(out.delete_from(&mut mem.clone()));
    assert_eq!(c.holes(), []);
    c.close().unwrap();
    let r = report(&bytes_of(&mem));
    assert!(r.head_cut);
    linked(&r);
}

/// A lost piece beside a named hole is a gap, and the resume refuses it: a row covers the pieces it names alone.
#[test]
fn a_lost_piece_beside_a_hole_reads_as_a_gap() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 7);
    c.remove(&[2, 3]).unwrap();
    c.close().unwrap();
    for lost in [1, 4] {
        let mem = store_of(snapshot(&mem).iter().map(|(k, b)| (*k, &b[..])));
        mem.clone().remove(&lost).unwrap();
        let r = report(&bytes_of(&mem));
        assert!(
            r.links.contains(&ChainLink::Gap { missing: 3 }),
            "{lost}: {:?}",
            r.links
        );
        assert!(!r.is_whole());
        let e = PieceChain::resume_on(mem, OWNER, 0, options(PieceTapes::Each))
            .err()
            .expect("a lost piece is a gap");
        assert!(
            matches!(e, WriteError::Resume(ww_tape::ResumeError::Gap { .. })),
            "{e:?}"
        );
    }
}

/// Tapes put into a hole that nothing shows to be the pieces removed: a copy of a piece whose later ones are gone, and
/// bytes that are no piece. Neither breaks the chain, no removal takes them, and the call for them does.
#[test]
fn a_tape_in_a_hole_that_is_not_proven_is_named_and_kept() {
    let mem = MemPieces::new();
    let mut c = chain_at(&mem, 8);
    let copy = mem.get(&2).unwrap().unwrap().to_vec().unwrap();
    c.remove(&[1, 2, 3, 4, 5, 6]).unwrap();
    drop(c);
    put(&mut mem.clone(), 2, &copy).close().unwrap();
    let r = report(&bytes_of(&mem));
    assert_eq!(r.unproven, [1]);
    assert_eq!(r.links[0], ChainLink::Removed { pieces: 6 });
    assert!(r.strays.is_empty(), "{r:?}");
    put(&mut mem.clone(), 4, b"no piece at all")
        .close()
        .unwrap();

    let mut c = resume(&mem);
    assert_eq!(seqs(c.closed()), [0, 7]);
    assert_eq!(seqs(c.left()), Vec::<u64>::new());
    let found: Vec<(u64, u64, u64)> = c
        .unproven()
        .iter()
        .map(|u| (u.tape, u.seq, u.bytes.get()))
        .collect();
    assert_eq!(found, [(2, 2, copy.len() as u64), (4, 4, 15)]);
    c.remove(&[]).unwrap();
    assert_eq!(mem.keys().unwrap(), [0, 2, 4, 7, 8]);
    for refused in [c.remove(&[2]).err(), c.remove_unproven(&[2, 7]).err()] {
        assert!(
            matches!(
                refused,
                Some(WriteError::Input(InputError::Removed(
                    RemovedRefusal::NotAtHand { .. }
                )))
            ),
            "{refused:?}"
        );
    }
    let gone = c.remove_unproven(&[4, 2]).unwrap();
    assert_eq!(gone.iter().map(|u| u.seq).collect::<Vec<_>>(), [2, 4]);
    assert_eq!(c.unproven(), []);
    assert_eq!(mem.keys().unwrap(), [0, 7, 8]);
    c.close().unwrap();
    assert!(report(&bytes_of(&mem)).is_whole());
}

/// A writer of piece `seq` with fixed ids and session.
fn writer_at(seq: u64) -> TapeWriter<MemSink> {
    writer_of(seq, ww_tape::Integrity::Full)
}

fn writer_of(seq: u64, integrity: ww_tape::Integrity) -> TapeWriter<MemSink> {
    let o = crate::resume::options(0);
    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    w.set_layout(o.layout).unwrap();
    w.set_producer(&o.producer);
    w.set_session(SessionTag::writable(0x686f_6c65)).unwrap();
    let head = PieceHead {
        ident: PieceIdent {
            id: PieceId([0xee; 16]),
            owner: OwnerId([3; 32]),
            seq,
        },
        prev: Some((ContentHash([0xdd; 32]), PieceId([0xcc; 16]))),
        prev_session: SessionTag::NONE,
        integrity,
        unlisted_keys_unknown: false,
    };
    w.begin_piece(&head, &[]).unwrap();
    w
}

/// A hole with ids made of its first and last number.
fn hole(first: u64, last: u64) -> RemovedHole {
    RemovedHole {
        first,
        last,
        first_id: PieceId([(first as u8).wrapping_add(1); 16]),
        last_id: PieceId([(last as u8).wrapping_add(1); 16]),
        last_hash: ContentHash([(last as u8).wrapping_add(1); 32]),
    }
}

/// The golden record of holes: a close naming a single piece and two holes, and a short close after it with the same
/// rows; they pin the bytes of the longer row in both forms of the close (`WW_TAPE_GOLDEN=update` rewrites it).
#[test]
fn golden_holes() {
    let mut w = writer_at(99);
    crate::reclose::write(&mut w, 0..2);
    let closed = crate::reclose::close(w);
    let (mut w, _) = crate::reclose::reopen(&closed, 0);
    let rows = [hole(1, 1), hole(3, 40), hole(50, 97)];
    w.record_holes(&rows).unwrap();
    let bytes = crate::reclose::close(w);
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert_eq!(r.pieces()[0].removed, rows);
    assert!(r.verify(0).unwrap().holds);
    assert_eq!(close_versions(&bytes).last(), Some(&HOLE_CLOSE_VERSION));
    crate::reclose::golden(&bytes, "holes");
}

/// What a writer takes of holes named before: one inside another goes into it, a part shared is refused.
#[test]
fn holes_named_again_are_one_row_or_refused() {
    let mut w = writer_at(99);
    w.record_holes(&[hole(3, 5), hole(7, 7)]).unwrap();
    let bigger = hole(2, 9);
    w.record_holes(&[bigger]).unwrap();
    w.record_holes(&[hole(4, 6), hole(2, 9)]).unwrap();
    assert_eq!(w.removed(), [bigger]);
    let other_end = RemovedHole {
        last_hash: ContentHash([0; 32]),
        ..bigger
    };
    let refused = |w: &mut TapeWriter<MemSink>, h| match w.record_holes(&[h]).unwrap_err() {
        WriteError::Input(InputError::Removed(why)) => why,
        e => panic!("{e:?}"),
    };
    use RemovedRefusal::{Backwards, Conflict, NotBefore};
    assert_eq!(refused(&mut w, hole(9, 12)), Conflict { seq: 9 });
    assert_eq!(refused(&mut w, other_end), Conflict { seq: 9 });
    assert_eq!(refused(&mut w, hole(50, 99)), NotBefore { seq: 99 });
    assert_eq!(
        refused(&mut w, hole(30, 20)),
        Backwards {
            first: 30,
            last: 20
        }
    );
    let two_ids = RemovedHole {
        first_id: PieceId([0; 16]),
        ..hole(20, 20)
    };
    assert_eq!(
        refused(&mut w, two_ids),
        Backwards {
            first: 20,
            last: 20
        }
    );
    assert_eq!(w.removed(), [bigger], "a refused call takes nothing");
}

/// A close takes `REMOVED_HOLES_MAX` holes and refuses one more; as many single pieces as before still go in.
#[test]
fn a_close_names_at_most_removed_holes_max() {
    let max = ww_tape::REMOVED_HOLES_MAX;
    let mut w = writer_at(u64::MAX);
    let all: Vec<RemovedHole> = (0..max as u64)
        .map(|i| hole(i * 3 + 1, i * 3 + 2))
        .collect();
    w.record_holes(&all).unwrap();
    let one_more = hole(1 << 40, (1 << 40) + 5);
    assert!(matches!(
        w.record_holes(&[one_more]),
        Err(WriteError::Input(InputError::Removed(
            RemovedRefusal::TooMany { max: m }
        ))) if m == max
    ));
    let bytes = crate::reclose::close(w);
    let r = TapeReader::open(&bytes[..]).unwrap();
    assert_eq!(r.pieces()[0].removed, all);
    // one long hole among more single pieces than that
    let mut w = writer_at(u64::MAX);
    let singles: Vec<RemovedHole> = (0..=max as u64).map(|i| hole(i * 2, i * 2)).collect();
    w.record_holes(&singles).unwrap();
    assert!(w.record_holes(&[one_more]).is_err());
    assert_eq!(w.removed().len(), max + 1);
}

/// A seal raises a piece whose close names holes: the piece written at Full from the same calls, rows and all.
#[test]
fn a_seal_keeps_the_holes_named() {
    let written = |integrity| {
        let mut w = writer_of(99, integrity);
        crate::reclose::write(&mut w, 0..2);
        w.record_holes(&[hole(1, 1), hole(3, 40)]).unwrap();
        crate::reclose::close(w)
    };
    let mut mem = MemPieces::new();
    put(&mut mem, 99, &written(ww_tape::Integrity::CrcOnly))
        .close()
        .unwrap();
    mem.seal(&99, None).unwrap().unwrap();
    let sealed = mem.get(&99).unwrap().unwrap().to_vec().unwrap();
    let r = TapeReader::open(&sealed[..]).unwrap();
    assert_eq!(r.pieces()[0].removed, [hole(1, 1), hole(3, 40)]);
    assert!(r.verify(0).unwrap().holds);
    assert_eq!(sealed, written(ww_tape::Integrity::Full));
}

/// A chain takes `REMOVED_HOLES_MAX` holes. One more is refused with nothing written or removed, and removing a kept
/// piece between two holes makes room.
#[test]
fn a_chain_refuses_a_hole_past_the_limit() {
    const MAX: u64 = ww_tape::REMOVED_HOLES_MAX as u64;
    let defs = defs();
    let mem = MemPieces::new();
    let mut c =
        PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(PieceTapes::Each)).unwrap();
    // pieces 1 and 2 are a hole, then every other piece
    let mut next = 4;
    let mut gone = vec![1, 2];
    while next < 2 * MAX + 2 {
        while c.seq() < (next + 1000).min(2 * MAX + 2) {
            c.cut_now(&defs).unwrap();
        }
        gone.extend((next..c.seq()).step_by(2));
        c.name_removed(&gone).unwrap();
        next = gone.last().unwrap() + 2;
        gone.clear();
        c.cut_now(&defs).unwrap();
        let out = c.take_deletable().unwrap().delete_from(&mut mem.clone());
        c.deleted(out);
        // the chain reads no closed piece it keeps: their memory may go
        for k in mem.keys().unwrap() {
            if k + 1 < c.seq() && k % 2 == 1 {
                mem.clone().remove(&k).unwrap();
            }
        }
    }
    c.cut_now(&defs).unwrap();
    c.cut_now(&defs).unwrap();
    assert_eq!(c.holes().len() as u64, MAX);
    let one_more = c.seq() - 1;
    let (closed, keys) = (c.closed().len(), mem.keys().unwrap());
    for r in [c.remove(&[one_more]).map(drop), c.name_removed(&[one_more])] {
        assert!(
            matches!(
                r,
                Err(WriteError::Input(InputError::Removed(
                    RemovedRefusal::TooMany { max }
                ))) if max as u64 == MAX
            ),
            "{r:?}"
        );
    }
    assert_eq!((c.closed().len(), mem.keys().unwrap()), (closed, keys));
    // piece 3 lies between the holes 1 to 2 and 4
    c.remove(&[3]).unwrap();
    assert_eq!(c.holes().len() as u64, MAX - 1);
    assert_eq!(spans(&c.holes()[..1]), [(1, 4)]);
    c.remove(&[one_more]).unwrap();
    assert_eq!(c.holes().len() as u64, MAX);
}

/// The same calls through a mux: pieces named, a cut, the deletes on this thread, a tape put into the hole.
#[test]
fn a_mux_names_pieces_for_the_next_cut() {
    let mem = MemPieces::new();
    let mux = TapeMux::create(
        mem.clone(),
        OWNER,
        0,
        &[],
        options(PieceTapes::Each),
        MuxOptions::default(),
    )
    .unwrap();
    for _ in 0..6 {
        mux.cut().unwrap();
    }
    let copy = mem.get(&2).unwrap().unwrap().to_vec().unwrap();
    mux.name_removed(&[1, 2, 3, 4]).unwrap();
    assert!(mux.take_deletable().unwrap().is_none());
    assert!(mux.name_removed(&[9]).is_err());
    mux.cut().unwrap();
    let out = mux.take_deletable().unwrap().expect("a cut came");
    mux.deleted(out.delete_from(&mut mem.clone())).unwrap();
    assert_eq!(mem.keys().unwrap(), [0, 5, 6, 7]);
    assert_eq!(spans(&mux.holes().unwrap()), [(1, 4)]);
    mux.close().unwrap();
    assert!(report(&bytes_of(&mem)).is_whole());

    put(&mut mem.clone(), 2, &copy).close().unwrap();
    let (mux, _) = TapeMux::resume(
        mem.clone(),
        OWNER,
        0,
        options(PieceTapes::Each),
        MuxOptions::default(),
    )
    .unwrap();
    let found = mux.unproven().unwrap();
    assert_eq!(found.iter().map(|u| u.seq).collect::<Vec<_>>(), [2]);
    assert_eq!(mux.remove_unproven(&[2]).unwrap(), found);
    assert_eq!(mem.keys().unwrap(), [0, 5, 6, 7]);
    mux.close().unwrap();
}

/// What the rows of removed pieces cost a close, as the book shows it: the close's own bytes without its padding.
#[test]
fn book_output_hole_rows() {
    let close_bytes = |holes: u64| {
        let mut w = writer_at(u64::MAX);
        let rows: Vec<RemovedHole> = (0..holes).map(|i| hole(i * 9 + 1, i * 9 + 8)).collect();
        w.record_holes(&rows).unwrap();
        let bytes = crate::reclose::close(w);
        let mut blocks = FileBlocks::new(&bytes[..]);
        while let Some(b) = blocks.next_block() {
            let b = b.unwrap();
            if b.kind == BlockKind::Close {
                return b.bytes().len();
            }
        }
        panic!("the piece has a close");
    };
    let mut out = String::from("holes   bytes of a close that names them\n");
    for holes in [0, 1_000, 45_000] {
        writeln!(out, "{holes:>5}   {:>9}", close_bytes(holes)).unwrap();
    }
    ww_tape_book_outputs::check("hole_rows.txt", &out);
}
