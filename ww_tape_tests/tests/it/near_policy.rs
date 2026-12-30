//! The near policy of a chain changed through its mux while it is written (MUX-1, TRACK-12): a chain in memory writes each
//! definition once, and gets the first copies once it is told to, with its next unit.

use std::sync::atomic::Ordering;

use exact_units::Bytes;
use ww_tape::{ChainOptions, MemPieces, NearPolicy, Slot, TrackNum};
use ww_tape_mux::{MuxError, MuxOptions, TapeMux, WriterOn};

use crate::definitions::writes_of;
use crate::mux::{
    OWNER, Rigged, contiguous, define, items_of, options, pieces, rigged_mux, send_chunk, whole,
};

/// No copy at all.
fn never() -> NearPolicy {
    NearPolicy {
        copy_first: Bytes::new(u64::MAX),
        copy_spacing: Bytes::new(u64::MAX),
        ..NearPolicy::default()
    }
}

/// The slots of the layout, the producer and the three tracks written.
fn slots() -> Vec<Slot> {
    let tracks = (1..4).map(|n| Slot::Track {
        number: TrackNum::new(n),
    });
    [Slot::Layout, Slot::Producer]
        .into_iter()
        .chain(tracks)
        .collect()
}

/// How often `piece` holds each of [slots].
fn records(piece: &[u8]) -> Vec<usize> {
    slots().iter().map(|s| writes_of(piece, *s).len()).collect()
}

/// A piece written without copies gets one of each definition with the next unit, however far back it was written, and so does each
/// piece after it. Setting the policy writes nothing; the one of before set again ends the copies.
#[test]
fn the_next_unit_writes_the_copies_a_new_policy_asks_for() {
    for writer in [WriterOn::Thread, WriterOn::Caller] {
        let mem = MemPieces::new();
        let mux = MuxOptions {
            writer,
            ..MuxOptions::default()
        };
        let mut chain: ChainOptions = options(0);
        chain.writer.near = never();
        let mux = TapeMux::create(mem.clone(), OWNER, 0, &[], chain, mux).unwrap();
        define(&mux);
        let senders = [1, 2, 3].map(|t| mux.chunks(TrackNum::new(t)).unwrap());
        let send = |range: std::ops::Range<u64>| {
            for k in range {
                for (t, s) in (0..).zip(&senders) {
                    send_chunk(s, t, k).unwrap();
                }
            }
        };
        send(0..20);
        mux.cut().unwrap();
        send(20..60);
        mux.flush().unwrap();
        let before = pieces(&mem);
        assert!(before[1].len() > 8 << 10, "{} bytes", before[1].len());
        let near = NearPolicy {
            copy_spacing: Bytes::new(u64::MAX),
            ..NearPolicy::default()
        };
        mux.set_near_policy(near).unwrap();
        assert!(pieces(&mem) == before, "a policy set writes nothing");
        send_chunk(&senders[0], 0, 60).unwrap();
        mux.flush().unwrap();
        let first = pieces(&mem).swap_remove(1);
        let once = records(&before[1]);
        assert_eq!(once, [1; 5]);
        let twice: Vec<_> = once.iter().map(|n| n * 2).collect();
        assert_eq!(records(&first), twice, "all with one unit");
        send_chunk(&senders[1], 1, 60).unwrap();
        send_chunk(&senders[2], 2, 60).unwrap();
        send(61..80);
        mux.cut().unwrap();
        send(80..120);
        mux.set_near_policy(never()).unwrap();
        mux.cut().unwrap();
        send(120..160);
        mux.close().unwrap();
        let pieces = pieces(&mem);
        let all: Vec<_> = pieces.iter().map(|p| records(p)).collect();
        assert_eq!(all[0], once, "a piece ended before stays as it is");
        assert_eq!(all[1..], [twice.clone(), twice, once]);
        for t in 0..3 {
            assert_eq!(contiguous(&items_of(&pieces, t)), 160 * 50);
        }
        whole(&pieces);
    }
}

/// A failed chain takes no policy: the call says why.
#[test]
fn a_failed_mux_refuses_a_near_policy() {
    let rigged = Rigged::new();
    let mux = rigged_mux(&rigged, 1 << 20);
    let s = mux.chunks(TrackNum::new(1)).unwrap();
    rigged.rig.fail.store(true, Ordering::SeqCst);
    send_chunk(&s, 0, 0).unwrap();
    let refused = mux.set_near_policy(NearPolicy::default());
    assert!(matches!(refused, Err(MuxError::Failed(_))), "{refused:?}");
}
