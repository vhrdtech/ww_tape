//! A piece written on after its close again and again (WRITE-22): what each append adds stays the same, and a
//! definition the piece holds near behind is not written again.

use ww_tape::{BlockKind, Definitions, FileBlocks, MemSink, Slot};
use ww_tape::{Layout, StatePolicy, SyncPolicy, TapeReader, TapeSink, TapeWriter, WriterOptions};

use crate::long_bundles::{bundle, define, definitions, slot_of};
use crate::pieces::{chunk, column};
use crate::reclose::{close, closes};

/// The length of the bundle the tests' one track names.
const LEN: usize = 5000;

/// The definitions of a track whose items are values of a bundle of [LEN] bytes, and the bundle's slot.
fn bundled() -> (Definitions, Slot) {
    (definitions(&[LEN]), slot_of(&define(&bundle(LEN))))
}

/// The default policies, without a sync.
pub(crate) fn options() -> WriterOptions {
    WriterOptions {
        sync: SyncPolicy::None,
        layout: Layout::UNALIGNED,
        ..WriterOptions::default()
    }
}

/// Resume the piece `bytes` under [options].
pub(crate) fn reopen(bytes: &[u8]) -> TapeWriter<MemSink> {
    let mut sink = MemSink::new();
    sink.write_all(bytes).unwrap();
    TapeWriter::resume_on(sink, options()).unwrap().0
}

/// A first piece under [options].
pub(crate) fn begin() -> TapeWriter<MemSink> {
    let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
    w.set_layout(options().layout).unwrap();
    w.begin_piece(&crate::resume::head(), &[]).unwrap();
    w
}

fn write(w: &mut TapeWriter<MemSink>, defs: &Definitions, k: u64) {
    let (head, starts) = chunk(0, k);
    w.write_chunk(defs, &head, &column(&starts)).unwrap();
}

/// A closed piece of chunks 0 to `closes`, closed after each.
fn closed_each(defs: &Definitions, closes: u64) -> Vec<Vec<u8>> {
    let mut w = begin();
    write(&mut w, defs, 0);
    let mut out = vec![close(w)];
    for k in 1..closes {
        let mut w = reopen(out.last().unwrap());
        write(&mut w, defs, k);
        out.push(close(w));
    }
    out
}

/// Where the records of `slot` lie in `bytes`.
fn writes(bytes: &[u8], slot: Slot) -> Vec<u64> {
    crate::definitions::writes_of(bytes, slot)
}

/// Where the records of `slot` lie in `bytes` from the block at `from` on.
fn written_from(bytes: &[u8], from: usize, slot: Slot) -> Vec<u64> {
    writes(&bytes[from..], slot)
}

/// Every append adds the same bytes, far fewer than the bundle, and the bundle is there with its copies alone.
#[test]
fn an_append_adds_no_definition_again() {
    let (defs, slot) = bundled();
    let tapes = closed_each(&defs, 40);
    let added: Vec<usize> = tapes.windows(2).map(|w| w[1].len() - w[0].len()).collect();
    // one append writes the bundle's copy, once a sector lies between
    let (copy, later): (Vec<usize>, Vec<usize>) = added.iter().partition(|n| **n >= LEN);
    assert_eq!(copy.len(), 1, "bytes added: {added:?}");
    assert_eq!(later.iter().max(), later.iter().min(), "{added:?}");
    let last = tapes.last().unwrap();
    let at = writes(last, slot);
    let records_max = 1 + usize::from(StatePolicy::DEFAULT.copies.get());
    assert!(at.len() <= records_max, "the bundle lies at {at:?}");
    let r = TapeReader::open(&last[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    assert!(r.definitions_at(0, u64::MAX).unwrap().is_whole());
}

/// A definition whose newest record was damaged after the close is written again.
#[test]
fn a_damaged_definition_is_written_again() {
    let (defs, slot) = bundled();
    let mut bytes = closed_each(&defs, 3).pop().unwrap();
    let before = writes(&bytes, slot);
    let newest = *before.last().unwrap() as usize;
    bytes[newest + 1000] ^= 1;
    let mut w = reopen(&bytes);
    write(&mut w, &defs, 3);
    let after = written_from(&close(w), bytes.len(), slot);
    assert_eq!(after.len(), 1, "relied on the damaged one: {after:?}");
}

/// Where the index doesn't read, the writer knows nothing before the close: it writes the definitions again.
#[test]
fn an_unread_index_writes_the_definitions_again() {
    let (defs, _) = bundled();
    let mut bytes = closed_each(&defs, 1).pop().unwrap();
    let index = closes(&bytes)[0].1.final_index.unwrap() as usize;
    bytes[index + 40] ^= 0x10;
    let clock = Slot::Clock {
        number: ww_tape::ClockNum::new(crate::definitions::CLOCK),
    };
    // the index alone: a scan finds the definitions before the close, near behind. With the block before it damaged,
    // a newer one may lie there
    let last = *crate::keyed_carry::boundaries(&bytes)
        .iter()
        .rfind(|at| **at < index)
        .unwrap();
    for (damaged, again) in [(None, 0), (Some(last), 1)] {
        if let Some(at) = damaged {
            bytes[at + 36] ^= 0x10;
        }
        let mut w = reopen(&bytes);
        crate::reclose::write(&mut w, [1]);
        let out = close(w);
        assert_eq!(out[..bytes.len()], bytes[..]);
        let at = written_from(&out, bytes.len(), clock);
        assert_eq!(at.len(), again, "{at:?}");
    }
}

/// An append cut after any block and given its calls again ends with the bytes of the append without the crash:
/// the replay knows the same definitions before the close.
#[test]
fn a_cut_append_decides_as_without_the_cut() {
    let (defs, _) = bundled();
    let old = closed_each(&defs, 2).pop().unwrap();
    let mut w = reopen(&old);
    for k in 2..6 {
        write(&mut w, &defs, k);
    }
    let whole = close(w);
    let mut rd = FileBlocks::new(&whole[..]);
    let mut cuts = vec![];
    while let Some(b) = rd.next_block() {
        b.unwrap();
        cuts.push(rd.offset() as usize);
    }
    for cut in cuts.into_iter().filter(|c| *c >= old.len()) {
        let mut w = reopen(&whole[..cut]);
        let kept = w.sink().tape().to_vec().unwrap();
        for k in chunks(&kept)..6 {
            write(&mut w, &defs, k);
        }
        assert!(close(w) == whole, "cut at {cut} of {}", whole.len());
    }
}

/// The chunks in `bytes`.
fn chunks(bytes: &[u8]) -> u64 {
    let mut rd = FileBlocks::with_recovery(bytes, ww_tape::Recovery::Prefix);
    let mut n = 0;
    while let Some(Ok(b)) = rd.next_block() {
        n += u64::from(b.kind == BlockKind::Events);
    }
    n
}
