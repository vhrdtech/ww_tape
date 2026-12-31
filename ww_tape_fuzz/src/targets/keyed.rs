//! The keyed state targets: `tape-keyed` reads keyed items, key ids, keyed blocks and keyed index entries made from
//! the input, and a chain's carried keys torn where the input says; `tape-keyed-hostile` looks keys up in a piece of keyed puts whose keyed blocks and index entries lie
//! behind good CRCs, and resumes it.

use crate::hostile;
use ww_tape::index::{
    IndexBlock, IndexEntry, IndexHead, IndexKind, STATE_TRACK_ID, index_len, write_index,
};
use ww_tape::{
    Block, BlockId, BlockKind, BlockWriter, ClockNum, ClockTime, FLAG_REPEAT, ItemNum,
    KEY_HEAD_LEN, KeyId, KeyedItem, Medium, MemSink, OpenOptions, ReadError, ResumeError,
    STATE_KEY_LEN_MAX, SessionTag, TapeReader, TapeSink, TapeWriter, TrackId, TrackNum, WriteError,
};

/// `tape-keyed`: the input as a keyed item, as the items of a keyed block, and as the keyed fields of index entries.
///
/// An item that reads encodes to bytes that read the same; its key id is valid and decides only the prefixes the key
/// has. A keyed block reads exactly when each of its items does, and lists each record under its key id. A keyed
/// entry is written exactly when its fields are where a key may be, and reads back as written. A group of puts and
/// deletions of keys is refused exactly when it names a key twice, and else reads as its puts applied in order. A
/// chain's tape cut in a cut's piece reads its keys right or as not whole, and resumes to carry them all again.
pub fn keyed(data: &[u8]) {
    item(data);
    block(data);
    entries(data);
    group(data);
    torn_carry(data);
}

/// The owner of the chain [torn_carry] writes.
const CHAIN_OWNER: ww_tape::OwnerId = ww_tape::OwnerId([0x6b; 32]);

/// The live keys of a chain: those of [carry_tape] before its cut.
type Keys = std::collections::BTreeMap<Vec<u8>, Vec<u8>>;

/// The options of the chain [torn_carry] writes: every piece in one tape.
fn chain_options() -> ww_tape::ChainOptions {
    ww_tape::ChainOptions {
        tapes: ww_tape::PieceTapes::One,
        writer: hostile::keyed_options(),
        ..ww_tape::ChainOptions::default()
    }
}

/// A chain in one tape: 40 keys put, every seventh deleted, a cut, the key `/q` put after it. The tape, where its
/// second piece starts, and the keys live at the cut.
fn carry_tape() -> &'static (Vec<u8>, usize, Keys) {
    static T: std::sync::OnceLock<(Vec<u8>, usize, Keys)> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mem = ww_tape::MemPieces::new();
        let mut c =
            ww_tape::PieceChain::create_on(mem.clone(), CHAIN_OWNER, 0, &[], chain_options())
                .expect("a chain starts");
        let (defs, on) = hostile::keyed_definitions(None);
        let mut keys = Keys::new();
        for n in 0..40u8 {
            let key = format!("/k/{n:02}").into_bytes();
            c.put_key(&defs, on.keyed, i64::from(n), &key, &[n; 24])
                .expect("a key put");
            keys.insert(key, vec![n; 24]);
        }
        for n in (0..40u8).step_by(7) {
            let key = format!("/k/{n:02}").into_bytes();
            c.delete_key(&defs, on.keyed, 100 + i64::from(n), &key)
                .expect("a key deleted");
            keys.remove(&key);
        }
        c.cut_now(&defs).expect("a cut");
        let start = c.writer().expect("a chain writing").sink().base();
        c.put_key(&defs, on.keyed, 200, b"/q", b"after")
            .expect("a key put after the cut");
        drop(c);
        let tape = mem
            .get(&0)
            .expect("memory")
            .expect("the tape")
            .to_vec()
            .expect("the bytes");
        (tape, usize::try_from(start).expect("a small tape"), keys)
    })
}

/// Places a crash cuts [carry_tape] at, past its second piece's start, by name: right after the piece head, before the
/// carry, and inside the carry's third block. As `tape-keyed` inputs, and the tape cut there.
pub(crate) fn torn_carry_inputs() -> Vec<(&'static str, Vec<u8>, Vec<u8>)> {
    let (tape, start, _) = carry_tape();
    let mut ends = vec![0usize];
    while let Some(len) = tape
        .get(start + ends[ends.len() - 1]..)
        .and_then(|b| ww_tape::block_len(b).ok())
        .filter(|_| ends.len() < 4)
    {
        ends.push(ends[ends.len() - 1] + len);
    }
    [
        ("carry-never-written", ends[1]),
        ("carry-torn", ends[3] - 40),
    ]
    .into_iter()
    .map(|(what, n)| {
        let input = u16::try_from(n)
            .expect("a small piece")
            .to_le_bytes()
            .to_vec();
        (what, input, tape[..start + n].to_vec())
    })
    .collect()
}

/// The live keys of `track` in piece `i` of `bytes`, and whether they read whole.
fn keys_in(bytes: &[u8], i: usize, track: TrackNum) -> (Keys, bool) {
    let at = TapeReader::open(bytes)
        .expect("a tape a chain wrote opens")
        .keys_at(i, track, b"", u64::MAX)
        .expect("a lookup");
    let keys = at
        .items
        .iter()
        .map(|(k, s)| {
            let v = s.keyed().and_then(|k| k.value).expect("a live key's value");
            (k.clone(), v.to_vec())
        })
        .collect();
    (keys, at.is_whole())
}

/// The tape of [carry_tape] cut in its second piece where the first two bytes of the input say: a crash after the
/// cut, before its carry, inside it or after the put. The second piece reads the keys of the cut, or as not whole. A
/// resume, a close, a resume again and a cut, without a put: the last piece, read alone, holds every key, whole.
fn torn_carry(data: &[u8]) {
    let (tape, start, keys) = carry_tape();
    let Some(&[lo, hi]) = data.get(..2) else {
        return;
    };
    let span = tape.len().saturating_sub(*start).saturating_add(1);
    let at = start.saturating_add(usize::from(u16::from_le_bytes([lo, hi])) % span);
    let torn = &tape[..at];
    let (_, on) = hostile::keyed_definitions(None);
    // the put after the cut survives where the crash came after it
    let with_q = |got: &Keys| {
        let mut want = keys.clone();
        if got.contains_key(&b"/q"[..]) {
            want.insert(b"/q".to_vec(), b"after".to_vec());
        }
        want
    };
    if TapeReader::open(torn)
        .expect("a torn tape opens")
        .pieces()
        .len()
        > 1
    {
        let (got, whole) = keys_in(torn, 1, on.keyed);
        assert!(
            !whole || got == with_q(&got),
            "torn at {at}: keys read whole that aren't the cut's"
        );
    }
    let mem = ww_tape::MemPieces::new();
    mem.create_whole(&0)
        .expect("memory takes a tape")
        .write_all(torn)
        .expect("memory takes the bytes");
    let (c, _) = ww_tape::PieceChain::resume_on(mem.clone(), CHAIN_OWNER, 0, chain_options())
        .expect("a torn chain resumes");
    c.close().expect("a resumed chain closes");
    let (mut c, resumed) =
        ww_tape::PieceChain::resume_on(mem.clone(), CHAIN_OWNER, 0, chain_options())
            .expect("a closed chain resumes");
    let (defs, _) = hostile::keyed_definitions(Some(&resumed));
    c.cut_now(&defs).expect("a cut");
    c.close().expect("a chain closes");
    let out = mem
        .get(&0)
        .expect("memory")
        .expect("the tape")
        .to_vec()
        .expect("the bytes");
    let last = TapeReader::open(&out[..])
        .expect("a closed chain opens")
        .pieces()
        .len()
        .checked_sub(1)
        .expect("a piece");
    let (got, whole) = keys_in(&out, last, on.keyed);
    assert!(whole, "torn at {at}: the last piece's keys read not whole");
    assert_eq!(got, with_q(&got), "torn at {at}: the last piece's keys");
}

/// The input as a group of puts on a keyed track after a few keys put alone: a byte saying put or delete and the key's
/// length, the key, then for a put a byte giving the value's length and the value.
fn group(data: &[u8]) {
    let mut rest = data;
    let mut puts: Vec<(&[u8], Option<&[u8]>)> = vec![];
    while let Some((&op, tail)) = rest.split_first() {
        let n = usize::from(op & 0x0f).min(tail.len());
        let (key, tail) = tail.split_at(n);
        let (value, tail) = if op & 0x80 != 0 {
            (None, tail)
        } else {
            let Some((&m, tail)) = tail.split_first() else {
                break;
            };
            let (v, tail) = tail.split_at(usize::from(m % 64).min(tail.len()));
            (Some(v), tail)
        };
        puts.push((key, value));
        rest = tail;
        if puts.len() == 24 {
            break;
        }
    }
    let (defs, on) = hostile::keyed_definitions(None);
    let mut w = hostile::keyed_writer();
    let mut model = std::collections::BTreeMap::new();
    for key in [&b"/a"[..], b"/b", b""] {
        w.put_key(&defs, on.keyed, 0, key, b"before")
            .expect("a put");
        model.insert(key.to_vec(), b"before".to_vec());
    }
    let group: Vec<ww_tape::GroupPut<'_>> = puts
        .iter()
        .map(|(k, v)| match v {
            Some(v) => ww_tape::GroupPut::key(on.keyed, 1, k, v),
            None => ww_tape::GroupPut::delete_key(on.keyed, 1, k),
        })
        .collect();
    let twice = puts
        .iter()
        .enumerate()
        .any(|(i, (k, _))| puts[..i].iter().any(|(o, _)| o == k));
    match w.put_group(&defs, &group) {
        Err(WriteError::Input(ww_tape::InputError::Group(ww_tape::GroupRefusal::SlotTwice {
            ..
        }))) => {
            assert!(twice, "refused for a key twice");
            return;
        }
        Err(e) => panic!("a group of keys refused: {e}"),
        Ok(_) => assert!(!twice, "a key twice is refused"),
    }
    for (k, v) in &puts {
        match v {
            Some(v) => model.insert(k.to_vec(), v.to_vec()),
            None => model.remove(*k),
        };
    }
    let tape = w.sink().tape();
    w.close().expect("the piece closes");
    let bytes = tape.to_vec().expect("the bytes");
    let at = TapeReader::open(&bytes[..])
        .expect("a closed piece opens")
        .keys_at(0, on.keyed, b"", u64::MAX)
        .expect("a lookup");
    assert!(at.is_whole(), "a first piece holds every key");
    let got: std::collections::BTreeMap<Vec<u8>, Vec<u8>> = at
        .items
        .iter()
        .map(|(k, s)| {
            let v = s.keyed().and_then(|k| k.value).expect("a live key's value");
            (k.clone(), v.to_vec())
        })
        .collect();
    assert_eq!(got, model, "the keys in force after the group");
}

/// The input as one keyed item.
fn item(data: &[u8]) {
    let Ok(k) = KeyedItem::read(data) else {
        return;
    };
    assert!(k.key.len() <= STATE_KEY_LEN_MAX, "a key within the cap");
    let mut again = vec![];
    k.encode_into(&mut again)
        .expect("a key within the cap encodes");
    assert_eq!(again.len(), k.len());
    assert_eq!(
        KeyedItem::read(&again),
        Ok(k),
        "an item reads as it encodes"
    );
    let id = KeyId::of(k.key).expect("a key within the cap has an id");
    assert!(id.is_valid(), "a key's id is valid");
    assert_eq!(k.id(), Some(id));
    if k.key.len() <= KEY_HEAD_LEN {
        assert_eq!(id.key(), Some(k.key), "a short key is whole in its id");
    }
    for n in 0..=k.key.len().min(2 * KEY_HEAD_LEN) {
        assert_ne!(
            id.has_prefix(&k.key[..n]),
            Some(false),
            "the key has its own prefixes"
        );
    }
}

/// The input split into items (a length byte, then that many bytes), written as a keyed block of puts.
fn block(data: &[u8]) {
    let mut items: Vec<&[u8]> = vec![];
    let mut rest = data;
    while let Some((&n, tail)) = rest.split_first() {
        let n = usize::from(n % 32).min(tail.len());
        let (a, b) = tail.split_at(n);
        items.push(a);
        rest = b;
        if items.len() == 16 {
            break;
        }
    }
    if items.is_empty() {
        return;
    }
    let clock = ClockNum::new(1);
    let mut buf = vec![0u8; 4096];
    let id = BlockId::new(SessionTag::writable(1), 0);
    let mut w =
        BlockWriter::new(&mut buf, BlockKind::KeyedPuts, id, &[clock]).expect("a block starts");
    for (k, it) in items.iter().enumerate() {
        w.push(TrackNum::new(5), ClockTime::new(clock, k as i64), &[*it])
            .expect("a small item fits");
    }
    w.set_flags(FLAG_REPEAT);
    let len = w.finish();
    let bytes = &buf[..len];
    let all_read = items.iter().all(|i| KeyedItem::read(i).is_ok());
    let Ok(b) = Block::read(bytes) else {
        assert!(!all_read, "a keyed block of keyed items reads");
        return;
    };
    assert!(all_read, "a keyed block reads only when each item does");
    assert!(b.is_keyed(), "the block keeps its kind");
    let listed = IndexEntry::all_of_block(0, &b);
    assert_eq!(listed.len(), items.len(), "an entry per record");
    for (e, it) in listed.iter().zip(&items) {
        let k = KeyedItem::read(it).expect("read above");
        let s = e.state().expect("a state record's entry");
        assert_eq!(e.key, k.id());
        assert_eq!(s.deleted, k.value.is_none());
        assert_eq!(s.hash, ww_tape::ItemHash::of(it));
    }
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 4096,
        prev: None,
        page_entries: ww_tape::index::DEFAULT_PAGE_ENTRIES.get(),
    };
    let mut ix = vec![0u8; index_len(&head, &listed, &[])];
    let n =
        write_index(&mut ix, id, &head, &listed, &[], &[]).expect("a block's own entries write");
    let read = Block::read(&ix[..n]).expect("written good");
    let back: Vec<IndexEntry> = IndexBlock::read(&read)
        .expect("an index")
        .entries()
        .collect();
    assert_eq!(back, listed, "keyed entries read back");
}

/// The input as the keyed fields of index entries: 21 bytes each (flags, key length u32, key head, key hash).
fn entries(data: &[u8]) {
    let entries: Vec<IndexEntry> = data
        .as_chunks::<21>()
        .0
        .iter()
        .enumerate()
        .map(|(k, c)| {
            let len = u32::from_le_bytes(c[1..5].try_into().expect("4 bytes")) % 2048;
            let mut head = [0u8; KEY_HEAD_LEN];
            head.copy_from_slice(&c[5..13]);
            IndexEntry {
                offset: 64 * k as u64,
                len: 40,
                kind: if c[0] & 0x80 != 0 {
                    BlockKind::Events
                } else if c[0] & 0x40 != 0 {
                    BlockKind::KeyedPuts
                } else {
                    BlockKind::Records
                },
                level: c[0] & 0x10,
                tree: 0,
                track_id: if c[0] & 0x08 != 0 {
                    TrackId::new(7)
                } else {
                    STATE_TRACK_ID
                },
                number: 5,
                second: if c[0] & 0x04 != 0 { len ^ 1 } else { len },
                first_item: ItemNum::new(0),
                count: 0,
                first_tick: 0,
                last_tick: 0,
                latest_end: 0,
                repeat: true,
                relation_break: false,
                grid_start: false,
                unit: ww_tape::UnitHash::NONE,
                unhashed: false,
                range: None,
                tile: None,
                key: (c[0] & 0x01 != 0).then_some(KeyId {
                    head,
                    len,
                    hash: u64::from_le_bytes(c[13..21].try_into().expect("8 bytes")),
                }),
                deleted: c[0] & 0x02 != 0,
            }
        })
        .collect();
    let valid = entries.iter().all(|e| match e.key {
        None => {
            !(e.deleted
                || e.kind == BlockKind::KeyedPuts
                || (e.kind == BlockKind::Events && e.level != 0))
        }
        Some(key) => {
            e.track_id == STATE_TRACK_ID
                && e.kind == BlockKind::KeyedPuts
                && e.level == 0
                && key.len == e.second
                && key.is_valid()
        }
    });
    let head = IndexHead {
        kind: IndexKind::Checkpoint,
        self_offset: 1 << 20,
        prev: None,
        page_entries: ww_tape::index::DEFAULT_PAGE_ENTRIES.get(),
    };
    let mut buf = vec![0u8; index_len(&head, &entries, &[])];
    let id = BlockId::new(SessionTag::writable(1), 0);
    let n = match write_index(&mut buf, id, &head, &entries, &[], &[]) {
        Ok(n) if valid => n,
        Err(ww_tape::IndexError::Invalid(_)) if !valid => return,
        r => unreachable!("write_index gave {r:?} for keyed entries valid: {valid}"),
    };
    let b = Block::read(&buf[..n]).expect("written good");
    let back: Vec<IndexEntry> = IndexBlock::read(&b).expect("an index").entries().collect();
    assert_eq!(back, entries);
    for e in &back {
        if let (Some(key), Some(s)) = (e.key, e.state()) {
            assert_eq!(
                s.slot,
                ww_tape::Slot::Keyed {
                    track: TrackNum::new(5),
                    key
                }
            );
        }
    }
}

/// `tape-keyed-hostile`: a piece of keyed puts and deletions whose keyed blocks and index entries lie behind good
/// CRCs, or which is cut or damaged.
///
/// A key's lookup hands out only a record of that key before the place, its history only that key's records newest
/// first, a listing only live keys in order that may have the prefix and only values of keys that have it. Nothing
/// forged, a lookup that differs from the template's names why. A resume of the piece takes a new key and closes; a
/// resume that cuts after the key starts a piece whose keys read whole only when they are those of the piece before.
pub fn keyed_hostile(data: &[u8]) {
    let a = hostile::keyed_attacked(data);
    let f = a.bytes;
    let (_, on) = hostile::keyed_definitions(None);
    for options in readers() {
        if let Ok(r) = TapeReader::open_with(&f[..], options) {
            for i in 0..r.pieces().len() {
                lookups(&r, i, on.keyed);
            }
            if !a.forged {
                model(&r, f.len() as u64, on.keyed);
            }
        }
    }
    resume(&f);
    resume_and_cut(&f);
}

/// A file; a raw medium; a cache too small for the piece; read budgets that run out.
fn readers() -> [OpenOptions; 4] {
    let file = OpenOptions::default();
    [
        file,
        OpenOptions {
            medium: Medium::Raw,
            layout: Some(hostile::keyed_options().layout),
            ..file
        },
        OpenOptions {
            state_cache_max: exact_units::Count::new(1),
            ..file
        },
        OpenOptions {
            state_read_max: exact_units::Bytes::new(300),
            ..file
        },
    ]
}

/// The places a lookup of piece `i` asks at: its first, middle and last state entry, and its end.
fn places(r: &TapeReader<&[u8]>, i: usize) -> Vec<u64> {
    let Ok(entries) = r.state_entries(i) else {
        return vec![u64::MAX];
    };
    let n = entries.len();
    [0, n / 2, n.saturating_sub(1)]
        .into_iter()
        .filter_map(|k| entries.get(k).map(|(e, _)| e.offset.saturating_add(1)))
        .chain([u64::MAX])
        .collect()
}

/// Every key and prefix of the template looked up in piece `i`, each answer checked against what it asks.
fn lookups(r: &TapeReader<&[u8]>, i: usize, track: TrackNum) {
    for place in places(r, i) {
        for key in hostile::keyed_keys() {
            key_lookups(r, i, track, key, place);
        }
        for prefix in hostile::keyed_prefixes() {
            prefix_lookups(r, i, track, prefix, place);
        }
    }
}

/// Key `key` looked up at `place`: only its records, before the place, its history newest first.
fn key_lookups(r: &TapeReader<&[u8]>, i: usize, track: TrackNum, key: &[u8], place: u64) {
    if let Ok(found) = r.key_at(i, track, key, place)
        && let Some(item) = &found.item
    {
        let k = item.keyed().expect("a keyed record");
        assert_eq!(k.key, key, "the key asked");
        assert_eq!(ww_tape::ItemHash::of(&item.item), item.hash);
        assert!(item.offset < place, "before the place asked");
    }
    if let Ok(h) = r.key_history(i, track, key, place) {
        for w in h.items.windows(2) {
            assert!(w[0].offset >= w[1].offset, "newest first");
        }
        for item in &h.items {
            assert_eq!(item.keyed().map(|k| k.key), Some(key));
            assert!(item.offset < place, "a record before the place");
        }
    }
}

/// Prefix `prefix` listed at `place`: live keys in order that may have it, values only of keys that have it, each
/// a key the index lists.
fn prefix_lookups(r: &TapeReader<&[u8]>, i: usize, track: TrackNum, prefix: &[u8], place: u64) {
    let Ok(slots) = r.key_slots(i, track, prefix, place) else {
        return;
    };
    for w in slots.windows(2) {
        assert!(w[0].key < w[1].key, "each key once, in order");
    }
    for s in &slots {
        assert_eq!(s.key.has_prefix(prefix) == Some(true), s.sure);
        assert_ne!(s.key.has_prefix(prefix), Some(false));
        assert!(
            s.entry.offset < place,
            "a key's newest record before the place"
        );
        assert!(!s.entry.deleted, "a live key");
    }
    let Ok(at) = r.keys_at(i, track, prefix, place) else {
        return;
    };
    // without its head, a close that counts it first or another good block at its start says that nothing came before
    let first = r.head(i).is_ok_and(|p| match &p.head {
        _ if p.error.is_some() => false,
        Some((h, _)) => h.prev.is_none(),
        None => {
            let close = r.pieces()[i].close.as_ref();
            close.is_some_and(|(c, _)| c.ident.is_some_and(|d| d.seq == 0))
                || r.entries(i).is_ok_and(|es| {
                    let start = es.first().filter(|e| e.offset == 0);
                    start.is_some_and(|e| {
                        e.kind != BlockKind::PieceHead
                            && r.read_block(i, e, &mut Vec::new()).is_ok()
                    })
                })
        }
    });
    assert!(!(first && at.not_carried), "a first piece holds every key");
    for (key, item) in &at.items {
        let k = item.keyed().expect("a keyed record");
        assert_eq!(k.key, &key[..]);
        assert!(key.starts_with(prefix), "a key of the prefix");
        assert!(k.value.is_some(), "a live key");
        assert!(item.offset < place, "a value before the place");
        // the record decides a deletion: a key whose newest entry is marked deleted, by a forged mark or with its
        // block lost, lists its value though key_slots leaves it out
        let listed = slots.iter().any(|s| Some(s.key) == k.id());
        let marked = r.key_entries(i, track, key).is_ok_and(|es| {
            es.iter()
                .rev()
                .find(|(e, _)| e.offset < place)
                .is_some_and(|(_, s)| s.deleted)
        });
        assert!(
            listed || marked,
            "a key the index lists, live or marked deleted"
        );
    }
}

/// The template opened once.
fn template_reader() -> &'static TapeReader<&'static [u8]> {
    static T: std::sync::OnceLock<TapeReader<&'static [u8]>> = std::sync::OnceLock::new();
    T.get_or_init(|| TapeReader::open(hostile::keyed_template()).expect("the template opens"))
}

/// A piece damaged where a CRC finds it, or cut, nothing forged: each key's record and each prefix's live values
/// are the template's at the same place, or the answer names why.
fn model(r: &TapeReader<&[u8]>, len: u64, track: TrackNum) {
    let Some(p) = r
        .pieces()
        .first()
        .filter(|p| p.start == 0 && p.version.is_none())
    else {
        return;
    };
    let truth = template_reader();
    let end = p.end.min(len);
    for place in places(truth, 0) {
        let held = if place == u64::MAX { end } else { place };
        for key in hostile::keyed_keys() {
            let want = truth
                .key_at(0, track, key, held)
                .expect("the template's lookup")
                .item;
            let Ok(got) = r.key_at(0, track, key, place) else {
                continue;
            };
            if got.item.as_ref().map(|s| (s.offset, &s.item))
                != want.as_ref().map(|s| (s.offset, &s.item))
            {
                assert!(
                    !got.is_whole(),
                    "{key:?} at {place}: differs, nothing named"
                );
            }
        }
        for prefix in hostile::keyed_prefixes() {
            let want = truth
                .keys_at(0, track, prefix, held)
                .expect("the template's lookup");
            let Ok(got) = r.keys_at(0, track, prefix, place) else {
                continue;
            };
            let offsets = |k: &ww_tape::reader::KeysAt| -> Vec<(Vec<u8>, u64)> {
                k.items
                    .iter()
                    .map(|(key, s)| (key.clone(), s.offset))
                    .collect()
            };
            if offsets(&got) != offsets(&want) {
                assert!(
                    !got.is_whole(),
                    "{prefix:?} at {place}: differs, nothing named"
                );
            }
        }
    }
}

/// A resume of `f`: when it resumes, a new key put and a close a reader finds, the key in force at its end; or the
/// put refused when the piece's carry is lost. A final index refused before the resume stays in the piece: a lookup
/// after it may be refused the same way.
fn resume(f: &[u8]) {
    let refused = |b: &[u8]| match TapeReader::open(b) {
        Ok(r) => r
            .key_at(
                0,
                hostile::keyed_definitions(None).1.keyed,
                b"/resumed",
                u64::MAX,
            )
            .err()
            .filter(|e| matches!(e, ReadError::Index(_)))
            .map(|e| e.to_string()),
        Err(_) => None,
    };
    let refused_before = refused(f);
    let mut sink = MemSink::new();
    sink.write_all(f).expect("memory takes the bytes");
    let tape = sink.tape();
    let Ok((mut w, resumed)) = TapeWriter::resume_on(sink, hostile::keyed_options()) else {
        return;
    };
    let (defs, on) = hostile::keyed_definitions(Some(&resumed));
    match w.put_key(&defs, on.keyed, 1000, b"/resumed", b"v") {
        Ok(_) => {}
        // a carry a crash dropped, which a piece resumed alone can't put again
        Err(WriteError::Resume(ResumeError::KeysUnknown { track })) => {
            assert_eq!(track, on.keyed);
            return;
        }
        Err(e) => panic!("a resumed piece takes puts: {e}"),
    }
    w.close().expect("a resumed piece closes");
    let out = tape.to_vec().expect("the bytes");
    let r = TapeReader::open(&out[..]).expect("a closed piece opens");
    let last = r.pieces().len().checked_sub(1).expect("a piece");
    let found = match r.key_at(last, on.keyed, b"/resumed", u64::MAX) {
        Ok(found) => found,
        Err(e @ ReadError::Index(_)) if refused_before.is_some() => {
            assert_eq!(
                refused_before,
                Some(e.to_string()),
                "refused as before the resume"
            );
            return;
        }
        Err(e) => panic!("a lookup: {e:?}"),
    };
    assert_eq!(
        found
            .item
            .and_then(|s| s.keyed().and_then(|k| k.value.map(<[u8]>::to_vec))),
        Some(b"v".to_vec())
    );
}

/// A resume of `f`, a new key put and a cut: the next piece, read alone, holds every key the resumed piece holds at
/// its end, with its value, or says it may not. Where the cut is refused before the piece ends (no piece head), or a
/// reader refuses the resumed piece's lookups, nothing is compared.
fn resume_and_cut(f: &[u8]) {
    let mut sink = MemSink::new();
    sink.write_all(f).expect("memory takes the bytes");
    let tape = sink.tape();
    let Ok((mut w, resumed)) = TapeWriter::resume_on(sink, hostile::keyed_options()) else {
        return;
    };
    let (defs, on) = hostile::keyed_definitions(Some(&resumed));
    if w.put_key(&defs, on.keyed, 1000, b"/resumed", b"v").is_err() {
        return;
    }
    let next = MemSink::new();
    let next_tape = next.tape();
    let (_, w) = match w.cut_on(&defs, next) {
        Ok(cut) => cut,
        // refused before the piece ended, the writer handed back: a piece whose head the attack spoiled
        Err(e) if e.writer.is_some() => return,
        Err(e) => panic!("a resumed piece that took a key cuts: {}", e.error),
    };
    w.close().expect("the piece after the cut closes");
    let before = tape.to_vec().expect("the bytes");
    let after = next_tape.to_vec().expect("the bytes");
    let got = TapeReader::open(&after[..])
        .expect("the piece after the cut opens")
        .keys_at(0, on.keyed, b"", u64::MAX)
        .expect("a lookup in the piece after the cut");
    if !got.is_whole() {
        return;
    }
    let r = TapeReader::open(&before[..]).expect("the resumed piece opens");
    let last = r.pieces().len().checked_sub(1).expect("a piece");
    let want = match r.keys_at(last, on.keyed, b"", u64::MAX) {
        Ok(want) => want,
        Err(ReadError::Index(_)) => return,
        Err(e) => panic!("a lookup in the resumed piece: {e:?}"),
    };
    let values = |k: &ww_tape::reader::KeysAt| -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        k.items
            .iter()
            .map(|(key, s)| {
                let value = s.keyed().and_then(|k| k.value.map(<[u8]>::to_vec));
                (key.clone(), value)
            })
            .collect()
    };
    assert!(
        want.is_whole(),
        "the piece after the cut reads whole, the resumed piece doesn't"
    );
    assert_eq!(
        values(&got),
        values(&want),
        "the carry differs from the keys in force"
    );
}
