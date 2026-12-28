//! The cut policy of a chain changed while it is written (WRITE-1, MUX-1): the next check goes by it, for the whole
//! piece being written, and the change alone writes nothing and cuts nothing.

use std::sync::atomic::Ordering;
use std::time::Duration;

use exact_units::{Bytes, Count};
use ww_tape::{ChainOptions, ClockRef, CutPolicy, Definitions, MemPieces, PieceChain, TrackNum};
use ww_tape_mux::{MuxError, MuxOptions, TapeMux, WriterOn};

use crate::clock::HandClock;
use crate::mux::{
    OWNER, Rigged, contiguous, define, defs, items_of, options, pieces, rigged_mux, send_chunk,
    whole,
};
use crate::pieces::chunk;

/// No limit: never a cut by policy.
const NEVER: CutPolicy = CutPolicy {
    bytes: Bytes::new(0),
    chunks: Count::new(0),
    interval: None,
};

fn chunks(n: u64) -> CutPolicy {
    CutPolicy {
        chunks: Count::new(n),
        ..NEVER
    }
}

fn bytes(n: u64) -> CutPolicy {
    CutPolicy {
        bytes: Bytes::new(n),
        ..NEVER
    }
}

fn create(mem: &MemPieces, options: ChainOptions) -> PieceChain<MemPieces> {
    PieceChain::create_on(mem.clone(), OWNER, 0, &[], options).unwrap()
}

/// Write chunks `range` of track 1.
fn write(chain: &mut PieceChain<MemPieces>, defs: &Definitions, range: std::ops::Range<u64>) {
    for k in range {
        let (head, starts) = chunk(0, k);
        chain
            .write_chunk(defs, &head, &crate::pieces::column(&starts))
            .unwrap();
    }
}

/// How many chunks each piece holds.
fn per_piece(pieces: &[Vec<u8>]) -> Vec<usize> {
    let of = |p: &Vec<u8>| items_of(std::slice::from_ref(p), 0).len();
    pieces.iter().map(of).collect()
}

/// Small pieces, then none cut, then small ones again: each limit holds from the next chunk on, counting what the
/// piece holds. The change itself leaves every byte as it was.
#[test]
fn a_chain_cuts_by_the_policy_set_last() {
    let (mem, defs) = (MemPieces::new(), defs());
    let mut chain = create(&mem, options(2));
    write(&mut chain, &defs, 0..6);
    assert!(chain.cut_due(), "the third piece is full");

    let set = |chain: &mut PieceChain<MemPieces>, cut| {
        let before = pieces(&mem);
        chain.set_cut_policy(cut);
        assert_eq!(chain.cut_policy(), cut);
        assert_eq!(pieces(&mem), before, "a policy set writes nothing");
    };
    set(&mut chain, NEVER);
    assert!(!chain.cut_due(), "full by the old policy alone");
    write(&mut chain, &defs, 6..20);
    assert_eq!(chain.seq(), 2);

    set(&mut chain, chunks(3));
    assert_eq!(
        chain.seq(),
        2,
        "past the limit, yet cut only before a chunk"
    );
    assert!(chain.cut_due());
    write(&mut chain, &defs, 20..25);
    chain.close().unwrap();
    let pieces = pieces(&mem);
    assert_eq!(per_piece(&pieces), [2, 2, 16, 3, 2]);
    assert_eq!(contiguous(&items_of(&pieces, 0)), 25 * 50);
    whole(&pieces);
}

/// A limit in bytes raised and lowered: the pieces have the size in force while they were written.
#[test]
fn a_limit_in_bytes_changes_the_size_of_the_pieces() {
    let (mem, defs) = (MemPieces::new(), defs());
    let small = ChainOptions {
        cut: bytes(4 << 10),
        ..options(0)
    };
    let mut chain = create(&mem, small);
    write(&mut chain, &defs, 0..100);
    let before = chain.seq();
    assert!(before >= 5, "{before} cuts");
    chain.set_cut_policy(bytes(64 << 10));
    write(&mut chain, &defs, 100..400);
    chain.close().unwrap();
    let pieces = pieces(&mem);
    whole(&pieces);
    let len = |p: &Vec<u8>| p.len();
    let (first, rest) = pieces.split_at(usize::try_from(before).unwrap());
    let largest = first.iter().map(len).max().unwrap();
    // each but the last holds the new limit
    let least = rest[..rest.len() - 1].iter().map(len).min().unwrap();
    assert!(largest < 16 << 10 && least > 48 << 10, "{largest}, {least}");
}

/// A chain whose policy is set before its first chunk writes the bytes of one created with it.
#[test]
fn a_policy_set_first_is_the_policy_created_with() {
    let defs = defs();
    let written = |created: ChainOptions, set: Option<CutPolicy>| {
        let mem = MemPieces::new();
        let mut chain = create(&mem, created);
        if let Some(cut) = set {
            chain.set_cut_policy(cut);
        }
        write(&mut chain, &defs, 0..20);
        chain.close().unwrap();
        pieces(&mem)
    };
    let set = written(options(0), Some(chunks(3)));
    assert_eq!(set.len(), 7);
    assert_eq!(set, written(options(3), None));
}

/// An age set while a piece is written counts from the start of that piece.
#[test]
fn an_age_counts_from_the_start_of_the_piece() {
    let hand = HandClock::default();
    let mut created = options(0);
    created.writer.clock = ClockRef::new(hand.clone());
    let (mem, defs) = (MemPieces::new(), defs());
    let mut chain = create(&mem, created);
    write(&mut chain, &defs, 0..1);
    hand.advance(1500);
    let aged = |ms| CutPolicy {
        interval: Some(Duration::from_millis(ms)),
        ..NEVER
    };
    chain.set_cut_policy(aged(2000));
    assert!(!chain.cut_due());
    chain.set_cut_policy(aged(1000));
    assert!(chain.cut_due());
    write(&mut chain, &defs, 1..2);
    assert_eq!(chain.seq(), 1);
}

/// A resume goes by the policy it is given, not by one set before the crash: the tape holds none.
#[test]
fn a_resume_takes_the_policy_of_its_options() {
    let (mem, defs) = (MemPieces::new(), defs());
    let mut chain = create(&mem, options(2));
    write(&mut chain, &defs, 0..5);
    chain.set_cut_policy(NEVER);
    write(&mut chain, &defs, 5..9);
    drop(chain);
    let (mut chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, options(2)).unwrap();
    assert_eq!(chain.cut_policy(), chunks(2));
    write(&mut chain, &defs, 9..12);
    chain.close().unwrap();
    let pieces = pieces(&mem);
    assert_eq!(per_piece(&pieces), [2, 2, 5, 2, 1]);
    whole(&pieces);
}

/// Through a mux the policy lies between the units sent before it and those after, whoever writes; the handles
/// notice nothing.
#[test]
fn a_mux_sets_the_policy_between_units() {
    for writer in [WriterOn::Thread, WriterOn::Caller] {
        let mem = MemPieces::new();
        let mux = MuxOptions {
            writer,
            ..MuxOptions::default()
        };
        let mux = TapeMux::create(mem.clone(), OWNER, 0, &[], options(2), mux).unwrap();
        define(&mux);
        let s = mux.chunks(TrackNum::new(1)).unwrap();
        let send = |range: std::ops::Range<u64>| {
            for k in range {
                send_chunk(&s, 0, k).unwrap();
            }
        };
        send(0..6);
        mux.set_cut_policy(NEVER).unwrap();
        let before = pieces(&mem);
        assert_eq!(per_piece(&before), [2, 2, 2], "every unit sent before");
        send(6..20);
        mux.set_cut_policy(chunks(3)).unwrap();
        assert_eq!(per_piece(&pieces(&mem)), [2, 2, 16]);
        send(20..25);
        mux.close().unwrap();
        let pieces = pieces(&mem);
        assert_eq!(per_piece(&pieces), [2, 2, 16, 3, 2]);
        assert_eq!(contiguous(&items_of(&pieces, 0)), 25 * 50);
        whole(&pieces);
    }
}

/// A failed chain takes no policy: the call says why.
#[test]
fn a_failed_mux_refuses_a_policy() {
    let rigged = Rigged::new();
    let mux = rigged_mux(&rigged, 1 << 20);
    let s = mux.chunks(TrackNum::new(1)).unwrap();
    rigged.rig.fail.store(true, Ordering::SeqCst);
    send_chunk(&s, 0, 0).unwrap();
    let refused = mux.set_cut_policy(NEVER);
    assert!(matches!(refused, Err(MuxError::Failed(_))), "{refused:?}");
}
