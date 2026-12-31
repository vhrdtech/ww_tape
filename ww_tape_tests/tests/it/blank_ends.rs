//! A file whose last bytes are blank: written there and gone, so no lookup calls what lies before them the newest
//! (TRACK-5, TRACK-8). A file still being written may show its length before its bytes, which is no loss.

use std::cell::{Cell, RefCell};

use ww_tape::reader::{ByteSource, OpenOptions, OutOfRange};
use ww_tape::{
    Definitions, GroupPut, KeyId, Medium, MemPieces, OwnerId, PieceChain, PieceTapes, Slot,
    StatePolicy, TapeReader, TapeSink, TrackNum, TrackRepeat, TrackSpec,
};

use crate::order_clock::{column, options, rows, tapes};

const OWNER: OwnerId = OwnerId([0x3b; 32]);

struct Tracks {
    defs: Definitions,
    label: TrackNum,
    parts: TrackNum,
}

fn tracks() -> Tracks {
    let mut defs = Definitions::new();
    let clock = defs.define_clock(rows()).unwrap();
    let mut track = |name, repeat| {
        let spec = TrackSpec {
            repeat,
            ..column(clock, name, None)
        };
        defs.define_track(spec).unwrap()
    };
    let label = track("label", TrackRepeat::State(StatePolicy::DEFAULT));
    let parts = track("parts", TrackRepeat::Keyed(StatePolicy::DEFAULT));
    Tracks { defs, label, parts }
}

fn puts(t: &Tracks, tick: i64, value: &'static [u8]) -> [GroupPut<'static>; 2] {
    [
        GroupPut::state(t.label, tick, value),
        GroupPut::key(t.parts, tick, b"k", value),
    ]
}

/// A tape with `old` put, `closed` and written on or left open, then `new`: its bytes and where those of `new` start.
fn tape(t: &Tracks, closed: bool) -> (Vec<u8>, usize) {
    let mem = MemPieces::new();
    let o = options(PieceTapes::Each);
    let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], o.clone()).unwrap();
    chain.put_group(&t.defs, &puts(t, 1, b"old")).unwrap();
    if closed {
        chain.close().unwrap();
        chain = PieceChain::resume_on(mem.clone(), OWNER, 0, o).unwrap().0;
    }
    let from = tapes(&mem)[0].len();
    chain.put_group(&t.defs, &puts(t, 2, b"new")).unwrap();
    drop(chain);
    (tapes(&mem).remove(0), from)
}

/// Whether each lookup of the newest state calls its answer whole, all answers being `value`.
fn whole<S: ByteSource<Error = OutOfRange>>(
    r: &TapeReader<S>,
    t: &Tracks,
    value: &[u8],
) -> Vec<(&'static str, bool)> {
    let label = Slot::State { track: t.label };
    let key = Slot::Keyed {
        track: t.parts,
        key: KeyId::of(b"k").unwrap(),
    };
    let mut out = Vec::new();
    for (name, found) in [
        ("state_at", r.state_at(0, label, u64::MAX).unwrap()),
        ("state_at_tick", r.state_at_tick(0, label, 9).unwrap()),
        ("a key by tick", r.state_at_tick(0, key, 9).unwrap()),
    ] {
        assert!(found.item.as_ref().unwrap().item.ends_with(value), "{name}");
        out.push((name, found.is_whole()));
    }
    let keys = r.keys_at(0, t.parts, b"", u64::MAX).unwrap();
    assert!(keys.items[&b"k"[..]].item.ends_with(value));
    out.push(("keys_at", keys.is_whole()));
    let keys = r.keys_at_tick(0, t.parts, b"", i64::MAX).unwrap();
    out.push(("keys_at_tick", keys.is_whole()));
    let defs = r.definitions_at(0, u64::MAX).unwrap();
    out.push(("definitions_at", defs.is_whole()));
    out
}

fn assert_whole(got: &[(&str, bool)], want: bool, what: &str) {
    assert!(got.iter().all(|(_, w)| *w == want), "{what}: {got:?}");
}

#[test]
fn a_blank_end_of_a_file_is_named_until_a_resume_cuts_it() {
    let t = tracks();
    for closed in [true, false] {
        let (all, from) = tape(&t, closed);
        assert_whole(
            &whole(&TapeReader::open(&all[..]).unwrap(), &t, b"new"),
            true,
            "all",
        );
        for blank in [0x00, 0xff] {
            let what = format!("closed {closed}, {blank:#04x}");
            let mut bytes = all.clone();
            bytes[from..].fill(blank);
            let r = TapeReader::open(&bytes[..]).unwrap();
            assert_whole(&whole(&r, &t, b"old"), false, &what);
            let keys = r.keys_at(0, t.parts, b"", u64::MAX).unwrap();
            assert_eq!(keys.uncovered, vec![from as u64..u64::MAX; 1], "{what}");
            // a place before the blank bytes: nothing newer lies between
            let keys = r.keys_at(0, t.parts, b"", from as u64).unwrap();
            assert!(keys.is_whole(), "{what}");

            let raw = OpenOptions {
                medium: Medium::Raw,
                ..OpenOptions::default()
            };
            let r = TapeReader::open_with(&bytes[..], raw).unwrap();
            assert_whole(&whole(&r, &t, b"old"), true, &format!("raw, {what}"));
        }

        let mut bytes = all.clone();
        bytes[from..].fill(0);
        let mem = MemPieces::new();
        let mut sink = mem.create(&0).unwrap();
        sink.write_all(&bytes).unwrap();
        drop(sink);
        let o = options(PieceTapes::Each);
        let (mut chain, _) = PieceChain::resume_on(mem.clone(), OWNER, 0, o).unwrap();
        let bytes = tapes(&mem).remove(0);
        assert_whole(
            &whole(&TapeReader::open(&bytes[..]).unwrap(), &t, b"old"),
            true,
            "cut",
        );
        // a cut carries every item the resume found, none of them doubted
        chain.cut_now(&t.defs).unwrap();
        let pieces = chain.close().unwrap();
        let before = &pieces[0].piece;
        assert_eq!((before.keys_unknown, before.states_unknown), (0, 0));
        for bytes in tapes(&mem) {
            let got = whole(&TapeReader::open(&bytes[..]).unwrap(), &t, b"old");
            // the last lookup by tick of a later piece speaks of the pieces before it too
            let got: Vec<_> = got
                .into_iter()
                .filter(|(n, _)| *n != "keys_at_tick")
                .collect();
            assert_whole(&got, true, "cut on");
        }
    }
}

/// A file whose length is ahead of its bytes: those from `from` on read as zeros until `come`.
struct Ahead {
    bytes: RefCell<Vec<u8>>,
    from: usize,
    come: Cell<bool>,
}

impl ByteSource for Ahead {
    type Error = OutOfRange;

    fn size(&self) -> Result<u64, OutOfRange> {
        self.bytes.borrow().size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), OutOfRange> {
        self.bytes.borrow().read_at(offset, buf)?;
        if !self.come.get() {
            for (at, b) in (offset as usize..).zip(buf) {
                if at >= self.from {
                    *b = 0;
                }
            }
        }
        Ok(())
    }
}

#[test]
fn a_file_longer_than_its_bytes_for_a_moment_is_whole_once_they_come() {
    let t = tracks();
    for closed in [true, false] {
        let (bytes, from) = tape(&t, closed);
        let src = Ahead {
            bytes: RefCell::new(bytes),
            from,
            come: Cell::new(false),
        };
        let r = TapeReader::open(&src).unwrap();
        let keys = |r: &TapeReader<&Ahead>| r.keys_at(0, t.parts, b"", u64::MAX).unwrap();
        assert!(!keys(&r).is_whole());
        src.come.set(true);
        // the same reader: the tape as it was before the write
        assert!(keys(&r).is_whole());
        assert!(keys(&r).items[&b"k"[..]].item.ends_with(b"old"));
        let r = TapeReader::open(&src).unwrap();
        assert!(keys(&r).items[&b"k"[..]].item.ends_with(b"new"));
    }
}

/// Readers opened while a writer appends to a file never take its growing end for lost bytes.
#[test]
fn a_file_being_written_never_reads_as_blank_at_its_end() {
    let dir = crate::pieces::scratch("blank_ends_live");
    let path = dir.join("live.wwt");
    let t = tracks();
    let mut w = ww_tape_fs::writer::create(&path, ww_tape::SyncPolicy::default()).unwrap();
    w.put_group(&t.defs, &puts(&t, 1, b"old")).unwrap();
    std::thread::scope(|s| {
        let writer = s.spawn(|| {
            for tick in 2..3000 {
                w.put_group(
                    &t.defs,
                    &puts(&t, tick, if tick % 2 == 0 { b"new" } else { b"old" }),
                )
                .unwrap();
            }
        });
        let mut last = false;
        while !last {
            last = writer.is_finished();
            let r = TapeReader::open(ww_tape_fs::FileSource::open(&path).unwrap()).unwrap();
            let keys = r.keys_at(0, t.parts, b"", u64::MAX).unwrap();
            // a block half there is a cut, named as before
            let cut = r.pieces().last().unwrap().cut.is_some();
            assert!(keys.uncovered.is_empty() || cut, "{keys:?}");
        }
    });
}
