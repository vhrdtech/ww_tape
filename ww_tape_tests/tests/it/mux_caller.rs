//! A mux whose callers write, as in a browser page: the bytes of a writing thread, waits that write, a bounded turn per
//! frame, a chunk completed by its latency (MUX-7).

use std::thread;
use std::time::Duration;

use exact_units::Bytes;
use ww_tape::{MemPieces, TrackNum};
use ww_tape_mux::{
    ChunkSender, EventsOptions, MuxOptions, Pressure, Sent, TapeMux, WriterOn, write_queued,
};

use crate::mux::{OWNER, STATE, contiguous, define, items_of, options, pieces, send_chunk, whole};
use crate::mux_handles::{clock, events_track};
use crate::pieces::records;

fn on(writer: WriterOn) -> MuxOptions {
    MuxOptions {
        writer,
        ..MuxOptions::default()
    }
}

/// A chain cut every 5 chunks in memory, written by `mux`, its definitions placed.
fn start(mem: &MemPieces, mux: MuxOptions) -> TapeMux<MemPieces> {
    let mux = TapeMux::create(mem.clone(), OWNER, 0, &[], options(5), mux).unwrap();
    define(&mux);
    mux
}

/// The pieces of a chain of three chunk tracks, records and state, written by `writer`.
fn written(writer: WriterOn) -> Vec<Vec<u8>> {
    let mem = MemPieces::new();
    let mux = start(&mem, on(writer));
    let senders: Vec<_> = (1..4)
        .map(|t| mux.chunks(TrackNum::new(t)).unwrap())
        .collect();
    let log = mux.records();
    let state = mux.state(TrackNum::new(STATE)).unwrap();
    for k in 0..12u64 {
        for (t, s) in senders.iter().enumerate() {
            assert_eq!(send_chunk(s, t as u64, k).unwrap(), Sent::Queued);
        }
        log.send(records(crate::id(999), k as i64)).unwrap();
        state.put(k as i64, &[k as u8; 8]).unwrap();
        if k == 6 {
            mux.sync().unwrap();
        }
    }
    mux.close().unwrap();
    pieces(&mem)
}

#[test]
fn callers_write_the_bytes_of_a_writing_thread() {
    let by_callers = written(WriterOn::Caller);
    whole(&by_callers);
    assert!(by_callers.len() > 3, "the chain was cut");
    assert_eq!(by_callers, written(WriterOn::Thread));
}

/// The one thread fills the queue again and again: it writes instead of waiting for a thread that isn't there.
#[test]
fn a_full_queue_is_written_by_its_waiting_sender() {
    let mem = MemPieces::new();
    let small = MuxOptions {
        queue_bytes: Bytes::new(1),
        ..on(WriterOn::Caller)
    };
    let mux = start(&mem, small);
    let s = mux.chunks(TrackNum::new(1)).unwrap();
    for k in 0..20 {
        assert_eq!(send_chunk(&s, 0, k).unwrap(), Sent::Queued);
    }
    let stats = mux.stats();
    assert!(stats.waits > 0, "the queue was full: {stats:?}");
    mux.close().unwrap();
    let pieces = pieces(&mem);
    whole(&pieces);
    assert_eq!(items_of(&pieces, 0).len(), 20);
}

fn sender(mux: &TapeMux<MemPieces>) -> ChunkSender<MemPieces> {
    mux.chunks(TrackNum::new(1)).unwrap()
}

/// Without a budget a turn places one unit and says that more wait; the rest is placed by later turns, not by itself.
#[test]
fn a_turn_stops_at_its_budget() {
    let mem = MemPieces::new();
    let mux = start(&mem, on(WriterOn::Caller));
    let s = sender(&mux);
    for k in 0..4 {
        send_chunk(&s, 0, k).unwrap();
    }
    let placed = mux.stats().placed_units;
    assert!(write_queued(Duration::ZERO), "more units wait");
    assert_eq!(mux.stats().placed_units, placed + 1);
    assert!(!write_queued(Duration::MAX), "nothing waits");
    assert_eq!(mux.stats().placed_units, placed + 4);
    mux.close().unwrap();
}

/// A dropped mux places what was sent and leaves its piece unclosed, as one with a thread does.
#[test]
fn a_drop_writes_what_was_sent() {
    let [by_callers, by_thread] = [WriterOn::Caller, WriterOn::Thread].map(|w| {
        let mem = MemPieces::new();
        let mux = start(&mem, on(w));
        let s = sender(&mux);
        for k in 0..3 {
            send_chunk(&s, 0, k).unwrap();
        }
        drop(mux);
        pieces(&mem)
    });
    assert_eq!(by_callers, by_thread);
}

/// Callers on several threads take turns at one writer.
#[test]
fn callers_on_many_threads_lose_nothing() {
    let mem = MemPieces::new();
    let small = MuxOptions {
        queue_bytes: Bytes::new(4 << 10),
        ..on(WriterOn::Caller)
    };
    let mux = start(&mem, small);
    thread::scope(|scope| {
        for t in 0..4u32 {
            let s = mux.chunks(TrackNum::new(t + 1)).unwrap();
            scope.spawn(move || {
                for k in 0..50 {
                    assert_eq!(send_chunk(&s, u64::from(t), k).unwrap(), Sent::Queued);
                }
            });
        }
    });
    mux.close().unwrap();
    let pieces = pieces(&mem);
    whole(&pieces);
    for t in 0..4 {
        assert_eq!(items_of(&pieces, t).len(), 50, "track {t}");
        contiguous(&items_of(&pieces, t));
    }
}

/// A handle that drops units when the queue is full never writes: the page's next turn does.
#[test]
fn a_dropping_sender_waits_for_nothing() {
    let mem = MemPieces::new();
    let small = MuxOptions {
        queue_bytes: Bytes::new(1),
        ..on(WriterOn::Caller)
    };
    let mux = start(&mem, small);
    let s = sender(&mux).pressure(Pressure::Drop);
    assert_eq!(send_chunk(&s, 0, 0).unwrap(), Sent::Queued);
    assert_eq!(send_chunk(&s, 0, 1).unwrap(), Sent::Dropped);
    write_queued(Duration::MAX);
    assert_eq!(send_chunk(&s, 0, 2).unwrap(), Sent::Queued);
    mux.close().unwrap();
}

/// A quiet handle's chunk is completed by its latency in a turn, no call of the producer's needed.
#[test]
fn a_turn_completes_a_quiet_handles_chunk() {
    let mux = TapeMux::create(
        MemPieces::new(),
        OWNER,
        0,
        &[],
        options(0),
        on(WriterOn::Caller),
    )
    .unwrap();
    let c = mux.define_clock(clock()).unwrap();
    let track = mux.define_track(events_track(0, c)).unwrap();
    let options = EventsOptions {
        latency: Some(Duration::from_millis(5)),
        ..EventsOptions::default()
    };
    let mut h = mux.events(track, options).unwrap();
    h.push(1, 1, 0, b"alone").unwrap();
    while mux.stats().placed_units == 0 {
        write_queued(Duration::ZERO);
        thread::yield_now();
    }
    assert_eq!(mux.stats().latency_complete_count, 1);
    drop(h);
    mux.close().unwrap();
}
