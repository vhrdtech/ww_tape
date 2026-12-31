//! Every key of a keyed track as of a tick over a chain ([ChainPieces]), case by case: pieces removed, a stale carry
//! that an older writer left, a value that doesn't read, a wrong deletion mark, keys longer than the index holds
//! (TRACK-19). The random chains are in `keys_tick_model`.

use std::path::Path;

use ww_tape::reader::{
    CarryCheck, ChainPieces, ChainPiecesError, KeysAtTick, MissingWhat, OpenOptions,
};
use ww_tape::{
    Definitions, GroupPut, KeyedItem, Medium, MemPieces, OwnerId, PieceChain, PieceTapes,
    StatePolicy, TapeReader, TrackId, TrackNum, TrackRepeat, TrackSpec,
};

use crate::order_clock::{column, options, rows, tapes};

const OWNER: OwnerId = OwnerId([0x5c; 32]);

fn spec(clock: ww_tape::ClockNum) -> TrackSpec<'static> {
    TrackSpec {
        repeat: TrackRepeat::Keyed(StatePolicy::DEFAULT),
        ..column(clock, "parts", None)
    }
}

fn parts() -> TrackId {
    spec(ww_tape::ClockNum::new(1)).key.id()
}

/// A put of key and value, or a deletion.
type Change<'a> = (&'a str, Option<&'a str>);

/// A chain of a piece per list of `pieces`, each entry of it a tick and its changes in one group.
fn chain(pieces: &[&[(i64, &[Change<'_>])]]) -> Vec<Vec<u8>> {
    let mem = MemPieces::new();
    let o = options(PieceTapes::Each);
    let mut chain = PieceChain::create_on(mem.clone(), OWNER, 0, &[], o).unwrap();
    let mut defs = Definitions::new();
    let clock = defs.define_clock(rows()).unwrap();
    let track = defs.define_track(spec(clock)).unwrap();
    for (n, entries) in pieces.iter().enumerate() {
        if n > 0 {
            chain.cut_now(&defs).unwrap();
        }
        for (tick, changes) in *entries {
            let group: Vec<GroupPut<'_>> = changes
                .iter()
                .map(|(k, v)| match v {
                    Some(v) => GroupPut::key(track, *tick, k.as_bytes(), v.as_bytes()),
                    None => GroupPut::delete_key(track, *tick, k.as_bytes()),
                })
                .collect();
            chain.put_group(&defs, &group).unwrap();
        }
    }
    chain.close().unwrap();
    tapes(&mem)
}

/// A board's parts in three pieces: placed, moved, one deleted.
fn board() -> Vec<Vec<u8>> {
    chain(&[
        &[
            (1, &[("R1", Some("at 0,0")), ("R2", Some("at 5,0"))]),
            (2, &[("C1", Some("at 9,9"))]),
        ],
        &[(3, &[("R1", Some("at 2,0"))]), (4, &[("R2", None)])],
        &[(5, &[("C1", Some("at 9,8"))])],
    ])
}

fn open(tapes: &[Vec<u8>]) -> Vec<TapeReader<&[u8]>> {
    tapes
        .iter()
        .map(|t| TapeReader::open(&t[..]).unwrap())
        .collect()
}

fn pieces<'r, 't>(readers: &'r [TapeReader<&'t [u8]>]) -> Vec<(&'r TapeReader<&'t [u8]>, usize)> {
    readers.iter().map(|r| (r, 0)).collect()
}

/// The keys and values of `found`, read.
fn values(c: &ChainPieces<'_, &[u8]>, found: &KeysAtTick) -> Vec<(String, String)> {
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).unwrap();
    found
        .iter()
        .map(|p| {
            let read = c.read(p).unwrap();
            assert!(read.is_named && !read.mark_differs, "{read:?}");
            let item = read.item.unwrap();
            let k = item.keyed().unwrap();
            (text(k.key), text(k.value.unwrap()))
        })
        .collect()
}

fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
    of.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn a_version_and_what_changed_since() {
    let tapes = board();
    let readers = open(&tapes);
    let pieces = pieces(&readers);
    // --8<-- [start:version]
    // The pieces of the chain, oldest first. An order clock never goes back, so less needs reading.
    let chain = ChainPieces::new(&pieces).unwrap().rising();
    let version = chain
        .keys_at_tick(parts(), OwnerId::NONE, b"", 3)
        .unwrap()
        .expect("the track is defined");
    assert!(version.is_whole_if_rising());
    for place in version.iter() {
        // The key and the hash of its value are here already: a value is read only where it is needed.
        let read = chain.read(place).unwrap();
        assert!(read.is_named);
    }
    let since = chain
        .keys_changed(parts(), OwnerId::NONE, b"", 4..=5)
        .unwrap()
        .expect("the track is defined");
    // --8<-- [end:version]
    let want = [("C1", "at 9,9"), ("R1", "at 2,0"), ("R2", "at 5,0")];
    assert_eq!(values(&chain, &version), pairs(&want));
    let keys: Vec<(&[u8], bool)> = since
        .keys
        .iter()
        .map(|p| (p.key.key().unwrap(), p.deleted))
        .collect();
    assert_eq!(keys, [(&b"C1"[..], false), (b"R2", true)]);
}

#[test]
fn pieces_gone_say_from_which_tick_on_the_rest_answers() {
    let tapes = board();
    let readers = open(&tapes);
    let c = ChainPieces::new(&pieces(&readers)[1..]).unwrap();
    let ask = |tick| {
        c.keys_at_tick(parts(), OwnerId::NONE, b"", tick)
            .unwrap()
            .unwrap()
    };
    let gone = MissingWhat::PiecesGone {
        before: 0,
        pieces: Some(1),
    };
    for (tick, known) in [(2, false), (3, true), (5, true)] {
        let found = ask(tick);
        assert_eq!(found.known_from, Some(3));
        assert_eq!(found.missing.len(), 1);
        assert_eq!(found.missing[0].what, gone);
        assert_eq!(found.is_whole_if_rising(), known, "tick {tick}");
        // the piece removed may hold a put later than the tick
        assert!(!found.is_whole());
    }
    assert!(ask(i64::MAX).is_whole());

    // the last piece alone, by the reader of it
    let r = &readers[2];
    let track = TrackNum::new(1);
    let found = r.keys_at_tick(0, track, b"", 4).unwrap();
    assert!(!found.is_whole_if_rising());
    let found = r.keys_at_tick(0, track, b"", 5).unwrap();
    assert!(found.is_whole_if_rising());
    assert_eq!(found.iter().count(), 2);
}

#[test]
fn pieces_out_of_order_or_of_another_chain_are_refused() {
    let tapes = board();
    let readers = open(&tapes);
    let p = pieces(&readers);
    for (list, at) in [(vec![p[1], p[0]], 1), (vec![p[0], p[1], p[1]], 2)] {
        assert!(
            matches!(ChainPieces::new(&list), Err(ChainPiecesError::NotAfter(n)) if n == at),
            "{at}"
        );
    }
    let gap = ChainPieces::new(&[p[0], p[2]]).unwrap();
    let found = gap
        .keys_at_tick(parts(), OwnerId::NONE, b"", 3)
        .unwrap()
        .unwrap();
    assert!(!found.is_whole_if_rising(), "{found:?}");
    let found = gap
        .keys_at_tick(parts(), OwnerId::NONE, b"", 5)
        .unwrap()
        .unwrap();
    assert!(found.is_whole_if_rising(), "{found:?}");
}

#[test]
fn an_unknown_track_is_none() {
    let tapes = board();
    let readers = open(&tapes);
    let c = ChainPieces::new(&pieces(&readers)).unwrap();
    let other = OwnerId([1; 32]);
    assert_eq!(c.keys_at_tick(parts(), other, b"", 5).unwrap(), None);
    assert_eq!(c.keys_changed(parts(), other, b"", 0..=5).unwrap(), None);
}

#[test]
fn a_key_past_the_index_says_that_only_the_record_decides_a_prefix() {
    let tapes = chain(&[&[(
        1,
        &[
            ("motor/pid/kp", Some("1")),
            ("motor/pid/ki", Some("2")),
            ("motor/pi", Some("3")),
        ],
    )]]);
    let readers = open(&tapes);
    let c = ChainPieces::new(&pieces(&readers)).unwrap();
    let ask = |prefix: &[u8]| {
        let found = c.keys_at_tick(parts(), OwnerId::NONE, prefix, 1).unwrap();
        found.unwrap().iter().map(|p| p.sure).collect::<Vec<_>>()
    };
    assert_eq!(ask(b"motor/p"), [true; 3]);
    assert_eq!(ask(b"motor/pid/kp"), [false; 2]);
}

#[test]
fn a_value_that_does_not_read_gives_the_older_one_and_says_so() {
    let mut tapes = board();
    let place = {
        let readers = open(&tapes);
        let c = ChainPieces::new(&pieces(&readers)).unwrap();
        let found = c
            .keys_at_tick(parts(), OwnerId::NONE, b"C1", 5)
            .unwrap()
            .unwrap();
        *found.iter().next().unwrap()
    };
    assert_eq!(place.piece, 2);
    // the end of the block: the index still lists it
    let at = usize::try_from(place.offset).unwrap() + 40;
    tapes[2][at] ^= 0xff;
    let readers = open(&tapes);
    let c = ChainPieces::new(&pieces(&readers)).unwrap();
    let read = c.read(&place).unwrap();
    assert!(!read.is_named);
    assert_eq!(read.lost.len(), 1);
    assert_eq!((read.lost[0].0, read.lost[0].1.offset), (2, place.offset));
    let item = read.item.unwrap();
    assert_eq!(
        KeyedItem::read(&item.item).unwrap().value,
        Some(&b"at 9,9"[..])
    );
}

/// `data_v2/stale-carry`: chains whose last piece carries an older value of the one key as whole, `unclosed.wwt` and
/// `closed.wwt`, and one cut again since, which carries it on.
#[test]
fn a_stale_carry_is_mended_from_the_pieces_before() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/it/data_v2/stale-carry");
    for name in ["unclosed.wwt", "closed.wwt", "cut-again.wwt"] {
        let bytes = std::fs::read(dir.join(name)).unwrap();
        let r = TapeReader::open(&bytes[..]).unwrap();
        let list: Vec<_> = (0..r.pieces().len()).map(|i| (&r, i)).collect();
        // the newest record of the key over all pieces is the truth
        let newest = (0..list.len())
            .flat_map(|i| r.state_entries(i).unwrap())
            .filter(|(_, s)| matches!(s.slot, ww_tape::Slot::Keyed { .. }))
            .max_by_key(|(e, s)| (s.ticks, e.offset))
            .unwrap()
            .1;
        let mut c = ChainPieces::new(&list).unwrap();
        let ask = |c: &ChainPieces<'_, &[u8]>, tick| {
            let found = c.keys_at_tick(parts(), OwnerId::NONE, b"", tick);
            found.unwrap().unwrap()
        };
        let stale = c.check_carries(parts(), OwnerId::NONE).unwrap();
        assert!(!stale.is_empty(), "{name}");
        let found = ask(&c, i64::MAX);
        assert_eq!(found.carry_check, CarryCheck::Chain, "{name}");
        let got: Vec<_> = found.iter().map(|p| (p.ticks, p.hash)).collect();
        assert_eq!(got, [(newest.ticks, newest.hash)], "{name}: {found:?}");
        assert!(found.is_whole(), "{name}: {found:?}");
        assert!(!found.mended.is_empty(), "{name}: {found:?}");
    }
}

/// A piece after another whose head doesn't read: nothing says that it carries the keys.
#[test]
fn a_piece_whose_head_is_lost_is_never_whole_alone() {
    let mut tapes = board();
    tapes[1][100] ^= 0xff;
    let readers = open(&tapes);
    let track = TrackNum::new(1);
    assert!(readers[1].head(0).unwrap().head.is_none());
    let found = readers[1].keys_at(0, track, b"", u64::MAX).unwrap();
    assert!(!found.is_whole(), "{found:?}");
    let found = readers[1].keys_at_tick(0, track, b"", i64::MAX).unwrap();
    assert!(
        !found.is_whole() && !found.is_whole_if_rising(),
        "{found:?}"
    );
    let c = ChainPieces::new(&pieces(&readers)).unwrap();
    for tick in [3, i64::MAX] {
        let found = c
            .keys_at_tick(parts(), OwnerId::NONE, b"", tick)
            .unwrap()
            .unwrap();
        assert!(found.is_whole_if_rising(), "{found:?}");
    }
}

/// A raw medium is blank past its data: that is its end, and nothing is missing there.
#[test]
fn blank_space_past_the_data_of_a_raw_medium_is_no_loss() {
    let mut bytes = board().remove(0);
    bytes.resize(bytes.len() + 100_000, 0xff);
    let raw = OpenOptions {
        medium: Medium::Raw,
        ..OpenOptions::default()
    };
    let r = TapeReader::open_with(&bytes[..], raw).unwrap();
    let found = r.keys_at_tick(0, TrackNum::new(1), b"", 2).unwrap();
    let past = |m: &ww_tape::reader::Missing| matches!(m.what, MissingWhat::Uncovered { .. });
    assert!(!found.missing.iter().any(past), "{found:?}");
    assert_eq!(found.iter().count(), 3);
}
