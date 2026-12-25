//! API bundles of any length up to [STATE_ITEM_MAX] on every path a definition takes (TRACK-3), and the tapes of
//! release 0.30.1, whose writer took at most 65,535 bytes: the same input gives the same definitions but for what a later
//! wire line adds, and both kinds of tape read the same way.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use shrink_wrap::prelude::*;
use ww_tape::{
    ChainOptions, CutPolicy, DefinitionKind, Definitions, Describe, DescribeError, Foreign,
    FullVersion, ItemHash, Items, Layout, MemPieces, MemSink, OwnerId, PieceChain, PieceStore,
    PieceTapes, STATE_ITEM_MAX, Schema, Slot, SyncPolicy, TapeReader, TapeSink, TapeWriter,
    TrackDef, TrackNum, TypeRef, TypedItem, Version, WireVersion, WriterOptions,
};
use ww_tape_mux::{ItemCarry, MuxOptions, TapeMux};

use crate::definitions::{CLOCK, clock, hold, record_blocks, track, writes_of};
use crate::pieces::{chunk, column, scratch};

const OWNER: OwnerId = OwnerId([0x6c; 32]);
/// The bundles of the kept tapes: one shorter than a block of carried definitions, one longer.
const KEPT: [usize; 2] = [300, 5000];
/// Lengths no 16-bit number holds.
const LONG: [usize; 2] = [80_000, 200_000];

/// A bundle of `len` bytes and the hash it is named by.
pub(crate) struct Bundle {
    hash: [u8; 32],
    bytes: Vec<u8>,
}

pub(crate) fn bundle(len: usize) -> Bundle {
    let bytes: Vec<u8> = (0..len as u32)
        .map(|i| (i.wrapping_mul(0x9e37_79b1) >> 24) as u8)
        .collect();
    Bundle {
        hash: *blake3::hash(&bytes).as_bytes(),
        bytes,
    }
}

pub(crate) fn define(b: &Bundle) -> Describe<'_> {
    Describe::Bundle {
        hash: RefVec::Slice { slice: &b.hash },
        bytes: RefVec::Slice { slice: &b.bytes },
    }
}

/// Track `number` of [track], holding `items`.
fn track_of(number: u32, items: Items<'_>) -> Describe<'_> {
    let Describe::Track(t) = track(number, CLOCK) else {
        unreachable!("track() gives a track")
    };
    Describe::Track(TrackDef { items, ..t })
}

/// Track `number`, its items values of the API of `bundle`.
fn typed_by(number: u32, bundle: &Bundle) -> Describe<'_> {
    let items = Items::WireWeaver {
        api: FullVersion::new("definitions_api", Version::new(0, 1, 0)),
        bundle: RefVec::Slice {
            slice: &bundle.hash,
        },
        path: RefVec::Slice {
            slice: &[UNib32(7)],
        },
        keys: RefVec::Slice { slice: &[] },
        item: None,
        wire: Some(WireVersion::new(1, 0)),
    };
    track_of(number, items)
}

/// The clock, the bundles of `lens`, and a track per bundle: number 1 of the first, 2 of the second.
pub(crate) fn definitions(lens: &[usize]) -> Definitions {
    let bundles: Vec<Bundle> = lens.iter().map(|n| bundle(*n)).collect();
    let mut batch = vec![clock(CLOCK)];
    batch.extend(bundles.iter().map(define));
    batch.extend(
        bundles
            .iter()
            .enumerate()
            .map(|(i, b)| typed_by(i as u32 + 1, b)),
    );
    let mut defs = Definitions::new();
    hold(&mut defs, &batch).unwrap();
    defs
}

/// A cut every three chunks.
fn options(tapes: PieceTapes) -> ChainOptions {
    ChainOptions {
        tapes,
        writer: WriterOptions {
            sync: SyncPolicy::None,
            layout: Layout::UNALIGNED,
            ..Default::default()
        },
        cut: CutPolicy {
            chunks: exact_units::Count::new(3),
            ..Default::default()
        },
    }
}

/// Write chunk `k` of the track of bundle `t`.
fn write<F: PieceStore>(c: &mut PieceChain<F>, defs: &Definitions, t: u64, k: u64) {
    let (head, starts) = chunk(t, k);
    c.write_chunk(defs, &head, &column(&starts)).unwrap();
}

/// Two chunks of the second bundle's track, then `rounds` of the first's: from the second piece on the second
/// bundle is there only as the cut carried it.
fn write_rounds<F: PieceStore>(c: &mut PieceChain<F>, defs: &Definitions, rounds: u64) {
    write(c, defs, 1, 0);
    write(c, defs, 1, 1);
    for k in 0..rounds {
        write(c, defs, 0, k);
    }
}

/// The tapes of a closed chain of three pieces whose tracks name bundles of `lens`.
fn closed(tapes: PieceTapes, lens: &[usize]) -> Vec<Vec<u8>> {
    let mem = MemPieces::new();
    let mut c = PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(tapes)).unwrap();
    write_rounds(&mut c, &definitions(lens), 6);
    let mut keys: Vec<u64> = c.close().unwrap().into_iter().map(|p| p.tape).collect();
    keys.dedup();
    keys.iter()
        .map(|k| mem.get(k).unwrap().unwrap().to_vec().unwrap())
        .collect()
}

/// A tape of two pieces, the second left without its close, as a killed writer leaves it.
fn unclosed(lens: &[usize]) -> Vec<u8> {
    let mem = MemPieces::new();
    let mut c =
        PieceChain::create_on(mem.clone(), OWNER, 0, &[], options(PieceTapes::One)).unwrap();
    write_rounds(&mut c, &definitions(lens), 2);
    drop(c);
    mem.get(&0).unwrap().unwrap().to_vec().unwrap()
}

/// The kept tapes by file name, as this build writes them.
fn kept() -> Vec<(String, Vec<u8>)> {
    let mut out = vec![
        (
            "whole.wwt".to_owned(),
            closed(PieceTapes::One, &KEPT).remove(0),
        ),
        ("unclosed.wwt".to_owned(), unclosed(&KEPT)),
    ];
    let pieces = closed(PieceTapes::Each, &KEPT);
    out.extend(
        pieces
            .into_iter()
            .enumerate()
            .map(|(i, b)| (format!("piece-{i}.wwt"), b)),
    );
    out
}

/// Where the tapes release 0.30.1 wrote with [kept] are.
fn kept_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/data_v2/v0.30.1")
}

/// The bundles each piece of `tape` defines, by hash, through the lookup every reader takes its definitions from.
fn bundles_read(tape: &[u8]) -> Vec<BTreeMap<Vec<u8>, Vec<u8>>> {
    let r = TapeReader::open(tape).unwrap();
    (0..r.pieces().len())
        .map(|i| {
            let at = r.definitions_at(i, u64::MAX).unwrap();
            assert!(at.is_whole(), "piece {i}: {:?}", at.lost);
            let mut out = BTreeMap::new();
            for item in at.items() {
                if let Describe::Bundle { hash, bytes } = Describe::from_ww_bytes(&item).unwrap() {
                    let had = out.insert(hash.as_slice().to_vec(), bytes.as_slice().to_vec());
                    assert_eq!(had, None, "piece {i}: a hash twice");
                }
            }
            out
        })
        .collect()
}

/// The bundles of `lens` by hash.
fn by_hash(lens: &[usize]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    lens.iter()
        .map(|n| bundle(*n))
        .map(|b| (b.hash.to_vec(), b.bytes))
        .collect()
}

/// Every piece of `tape` holds the bundles of `lens`, verifies, and reads on from its definitions.
fn holds(tape: &[u8], lens: &[usize]) {
    let want = by_hash(lens);
    let r = TapeReader::open(tape).unwrap();
    for (i, got) in bundles_read(tape).iter().enumerate() {
        assert!(
            *got == want,
            "piece {i}: bundles of {:?} bytes",
            lengths(got)
        );
        let v = r.verify(i).unwrap();
        assert!(v.holds, "piece {i}: {v:?}");
        let mut defs = Definitions::new();
        let at = r.definitions_at(i, u64::MAX).unwrap().items();
        defs.take_items(at.iter().map(Vec::as_slice)).unwrap();
    }
}

/// The bundles' lengths, for a failed check.
fn lengths(bundles: &BTreeMap<Vec<u8>, Vec<u8>>) -> Vec<usize> {
    bundles.values().map(Vec::len).collect()
}

/// The definitions of each piece of `tape` by slot, but the producer and the clocks: those state the wire line and the
/// owner, which `w2.1` added.
fn definitions_but_wire(tape: &[u8]) -> Vec<BTreeMap<Slot, Vec<u8>>> {
    let r = TapeReader::open(tape).unwrap();
    (0..r.pieces().len())
        .map(|i| {
            let at = r.definitions_at(i, u64::MAX).unwrap();
            at.items
                .iter()
                .filter(|(slot, _)| !matches!(slot, Slot::Producer | Slot::Clock { .. }))
                .map(|(slot, s)| (*slot, s.item.clone()))
                .collect()
        })
        .collect()
}

#[test]
fn tapes_of_0_30_1_read_the_same_bundles_and_are_written_the_same() {
    for (name, now) in kept() {
        let then = std::fs::read(kept_dir().join(&name)).unwrap();
        assert!(
            definitions_but_wire(&now) == definitions_but_wire(&then),
            "{name}: other definitions than 0.30.1 wrote"
        );
        for got in bundles_read(&then) {
            assert!(got == by_hash(&KEPT), "{name}: {:?}", lengths(&got));
        }
    }
}

/// The longest bundles 0.30.1 took read back from every piece.
#[test]
fn the_longest_16_bit_bundles_read() {
    let lens = [65_400, 65_535];
    holds(&closed(PieceTapes::One, &lens).remove(0), &lens);
}

/// Every tape shape holds long bundles in each piece: the ones a cut carried and the ones put before their data.
#[test]
fn long_bundles_are_in_every_piece() {
    for tapes in [PieceTapes::One, PieceTapes::Each] {
        for tape in closed(tapes, &LONG) {
            holds(&tape, &LONG);
        }
    }
}

/// The slot `d` fills.
pub(crate) fn slot_of(d: &Describe<'_>) -> Slot {
    let kind = match d {
        Describe::Bundle { .. } => DefinitionKind::Bundle,
        Describe::Schema(_) => DefinitionKind::Schema,
        _ => DefinitionKind::Item,
    };
    Slot::Own {
        kind,
        hash: ItemHash::of(&ww_tape::open::encode(d).unwrap()),
    }
}

/// A damaged block of a long bundle costs nothing where the writer put its copy.
#[test]
fn a_damaged_long_bundle_reads_from_its_copy() {
    let defs = definitions(&LONG);
    let sink = MemSink::new();
    let tape = sink.tape();
    let mut w = TapeWriter::create_on(sink, SyncPolicy::None);
    for k in 0..40 {
        let (head, starts) = chunk(0, k);
        w.write_chunk(&defs, &head, &column(&starts)).unwrap();
    }
    w.close().unwrap();
    let mut bytes = tape.to_vec().unwrap();
    let b = bundle(LONG[0]);
    let at = writes_of(&bytes, slot_of(&define(&b)));
    assert!(at.len() >= 2, "no copy: {at:?}");
    bytes[at[0] as usize + 1000] ^= 1;
    let want = by_hash(&LONG[..1]);
    assert!(bundles_read(&bytes) == [want], "the copy doesn't read");
}

/// A tape 0.30.1 left unclosed is written on: its bytes stay, and every hash reads once, of both releases.
#[test]
fn a_tape_of_0_30_1_goes_on_with_long_bundles() {
    let then = std::fs::read(kept_dir().join("unclosed.wwt")).unwrap();
    let mem = MemPieces::new();
    let mut sink = mem.create_whole(&0).unwrap();
    sink.write_all(&then).unwrap();
    drop(sink);
    let (mut c, _) =
        PieceChain::resume_on(mem.clone(), OWNER, 0, options(PieceTapes::One)).unwrap();
    let lens = [KEPT, LONG].concat();
    let defs = definitions(&lens);
    for k in 0..3 {
        write(&mut c, &defs, 2, k);
        write(&mut c, &defs, 3, k);
    }
    c.close().unwrap();
    let bytes = mem.get(&0).unwrap().unwrap().to_vec().unwrap();
    assert!(bytes.starts_with(&then), "a resume rewrote the old blocks");
    let read = bundles_read(&bytes);
    let lens_read: Vec<_> = read.iter().map(lengths).collect();
    assert!(read[0] == by_hash(&KEPT), "{lens_read:?}");
    assert!(read.last() == Some(&by_hash(&lens)), "{lens_read:?}");
}

/// A chain of files with long bundles is left unclosed, resumed and closed as one written in one go.
#[test]
fn a_chain_of_files_resumes_with_long_bundles() {
    let dir = scratch("long_bundles");
    let defs = definitions(&LONG);
    let options = options(PieceTapes::Each);
    let mut c = ww_tape_fs::chain::create(&dir, OWNER, 0, &[], options.clone()).unwrap();
    write_rounds(&mut c, &defs, 2);
    drop(c);
    let (mut c, _) = ww_tape_fs::chain::resume(&dir, OWNER, 0, options).unwrap();
    for k in 2..6 {
        write(&mut c, &defs, 0, k);
    }
    let done = c.close().unwrap();
    let want = closed(PieceTapes::Each, &LONG);
    assert_eq!(done.len(), want.len());
    for (p, want) in done.iter().zip(&want) {
        let got = std::fs::read(ww_tape_fs::FilePieces::new(&dir).path_of(p.tape)).unwrap();
        assert!(got == *want, "piece {}: other bytes", p.tape);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A relay takes the definitions from the producer's blocks and puts them on its own tape.
#[test]
fn a_relay_passes_long_bundles_on() {
    let from = closed(PieceTapes::Each, &LONG);
    let sink = MemSink::new();
    let tape = sink.tape();
    let mut w = TapeWriter::create_on(sink, SyncPolicy::None);
    let mut defs = Definitions::new();
    for b in record_blocks(&from[0]) {
        w.relay_block(&mut defs, &b.bytes).unwrap();
    }
    w.close().unwrap();
    holds(&tape.to_vec().unwrap(), &LONG);
}

/// A mux holds long bundles, puts them, and carries them over its cuts.
#[test]
fn a_mux_carries_long_bundles() {
    let mem = MemPieces::new();
    let options = options(PieceTapes::Each);
    let mux = TapeMux::create(mem.clone(), OWNER, 0, &[], options, MuxOptions::default()).unwrap();
    let Describe::Clock(c) = clock(CLOCK) else {
        unreachable!("clock() gives a clock")
    };
    mux.define_clock(c.spec()).unwrap();
    let bundles = LONG.map(bundle);
    mux.define_all(&bundles.each_ref().map(define)).unwrap();
    let tracks: Vec<TrackNum> = bundles
        .iter()
        .zip(1..)
        .map(|(b, n)| match typed_by(n, b) {
            Describe::Track(t) => mux.define_track(t.spec()).unwrap(),
            _ => unreachable!("typed_by() gives a track"),
        })
        .collect();
    mux.put_definitions(&tracks).unwrap();
    mux.cut().unwrap();
    mux.close().unwrap();
    let pieces = crate::mux_multi::pieces(&mem);
    assert_eq!(pieces.len(), 2);
    for p in &pieces {
        holds(p, &LONG);
    }
}

/// A typed item and a schema longer than 65,535 bytes are written and read as a bundle is.
#[test]
fn long_schemas_and_typed_items_are_held() {
    let text = bundle(LONG[0]);
    let schema = Describe::Schema(Schema {
        hash: RefVec::Slice { slice: &text.hash },
        media_type: "text/x-protobuf",
        bytes: RefVec::Slice { slice: &text.bytes },
    });
    let item = TypedItem {
        ty: TypeRef {
            bundle: RefVec::Slice { slice: &[] },
            krate: FullVersion::new("tests", Version::new(0, 1, 0)),
            path: "RunDescribe",
            wire: Some(WireVersion::new(1, 0)),
        },
        value: RefVec::Slice { slice: &text.bytes },
    };
    let mem = MemPieces::new();
    let options = options(PieceTapes::Each);
    let mux = TapeMux::create(mem.clone(), OWNER, 0, &[], options, MuxOptions::default()).unwrap();
    let Describe::Clock(c) = clock(CLOCK) else {
        unreachable!("clock() gives a clock")
    };
    mux.define_clock(c.spec()).unwrap();
    mux.define_all(core::slice::from_ref(&schema)).unwrap();
    let foreign = Items::Foreign(Foreign {
        name: "com.example.frame",
        media_type: "",
        version: "3",
        schema: RefVec::Slice { slice: &text.hash },
    });
    let Describe::Track(t) = track_of(1, foreign) else {
        unreachable!("track_of() gives a track")
    };
    let number = mux.define_track(t.spec()).unwrap();
    mux.put_definitions(&[number]).unwrap();
    mux.put_item(&item, ItemCarry::Every).unwrap();
    mux.cut().unwrap();
    mux.close().unwrap();
    let pieces = crate::mux_multi::pieces(&mem);
    assert_eq!(pieces.len(), 2);
    for (i, p) in pieces.iter().enumerate() {
        let r = TapeReader::open(&p[..]).unwrap();
        let at = r.definitions_at(0, u64::MAX).unwrap();
        for want in [&schema, &Describe::Item(item.clone())] {
            let held = at.items.get(&slot_of(want)).map(|s| s.item.as_slice());
            assert!(
                held.is_some_and(|b| Describe::from_ww_bytes(b).as_ref() == Ok(want)),
                "piece {i}: {:?}",
                slot_of(want)
            );
        }
    }
}

/// The longest bundle a block holds is written; one byte more is refused as it is defined, with its size.
#[test]
fn a_bundle_no_block_holds_is_refused_when_defined() {
    let hash = [7; 32];
    let of = |bytes| Describe::Bundle {
        hash: RefVec::Slice { slice: &hash },
        bytes: RefVec::Slice { slice: bytes },
    };
    let zeros = vec![0; STATE_ITEM_MAX + 1];
    let near = STATE_ITEM_MAX - 100;
    let head = ww_tape::open::encode(&of(&zeros[..near])).unwrap().len() - near;
    let longest = STATE_ITEM_MAX - head;
    let mut defs = Definitions::new();
    for (bytes, len) in [
        (longest + 1, STATE_ITEM_MAX + 1),
        // refused by its bytes alone, before it is encoded
        (zeros.len(), zeros.len() + hash.len()),
    ] {
        let e = defs.define(&of(&zeros[..bytes])).unwrap_err();
        assert!(
            matches!(e, DescribeError::TooLong { len: l } if l == len),
            "{e:?}"
        );
        assert!(e.to_string().contains(&len.to_string()), "{e}");
        assert!(defs.bundle(&hash).is_none(), "held though refused");
    }
    defs.define(&of(&zeros[..longest])).unwrap();
    assert!(defs.bundle(&hash).is_some());
}

/// A bundle's item whose length says more than its bytes hold is an error, wherever it was cut: the length is checked
/// against the item before a byte is taken. No byte of the lengths makes one read past the item.
#[test]
fn a_length_past_the_item_is_refused() {
    let b = bundle(LONG[0]);
    let item = ww_tape::open::encode(&define(&b)).unwrap();
    // the lengths are the item's last bytes
    let lengths_at = item.len() - 8;
    for lost in [1, 1000, 16_000, LONG[0] - 1] {
        let mut cut = item.clone();
        cut.drain(lengths_at - lost..lengths_at);
        assert!(Describe::from_ww_bytes(&cut).is_err(), "{lost} bytes lost");
    }
    for at in lengths_at..item.len() {
        for byte in 0..=255 {
            let mut bad = item.clone();
            bad[at] = byte;
            if let Ok(Describe::Bundle { hash, bytes }) = Describe::from_ww_bytes(&bad) {
                assert!(hash.len() + bytes.len() < item.len(), "byte {at}: {byte}");
            }
        }
    }
}
