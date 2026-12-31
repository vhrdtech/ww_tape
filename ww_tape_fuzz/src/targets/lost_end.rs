//! A piece closed more than once that lost whole sectors, its last append whole or torn, read and resumed (WRITE-2).
//! Neither panics. A resume that goes on keeps every byte it says it keeps, names holes within them, gives no item or
//! row before a hole away: its next close holds the rows of every track, and the piece opens again after it. One that
//! refuses leaves the bytes as they are.
//!
//! Input: a mode byte (bit 0 aligned, bits 2 to 3 the appends after the first close: 1 to 4, bit 7 a first session on
//! many tracks, so the closes after it are short ones), a byte per append as `tape-reclose` takes them, a cut (u16
//! little endian, modulo the last append's length + 1), then the sectors lost, an offset each (u16 little endian,
//! modulo the bytes left).
use ww_tape::{MemSink, Resumed, TapeReader, TapeSink, TapeWriter};

use super::reclose::{FirstTracks, append, build, close, defs, reopen};

/// Bytes a disk loses together.
const SECTOR: usize = 512;

pub fn lost_end(data: &[u8]) {
    let (mode, rest) = data.split_first().map_or((0, data), |(m, r)| (*m, r));
    let aligned = mode & 1 != 0;
    let tracks = if mode & 0x80 == 0 {
        FirstTracks::One
    } else {
        FirstTracks::Many
    };
    let count = usize::from((mode >> 2) & 3) + 1;
    let appends: Vec<u8> = (0..count)
        .map(|k| rest.get(k).copied().unwrap_or(0))
        .collect();
    let (mut bytes, made) = build(aligned, tracks, &appends);
    let words = rest.get(count..).unwrap_or_default().as_chunks::<2>().0;
    let mut words = words.iter().map(|w| usize::from(u16::from_le_bytes(*w)));
    let last = made[made.len() - 2].end;
    let cut = words.next().unwrap_or(usize::MAX) % (bytes.len() - last + 1);
    bytes.truncate(last + cut);
    for at in words {
        let from = at % bytes.len() / SECTOR * SECTOR;
        let to = bytes.len().min(from + SECTOR);
        bytes[from..to].fill(0);
    }
    if let Ok(r) = TapeReader::open(&bytes[..]) {
        let _ = r.verify(0).map(|v| v.holds);
        let _ = r.lost_stretches(0);
    }
    let mut sink = MemSink::new();
    sink.write_all(&bytes).expect("memory takes the bytes");
    let tape = sink.tape();
    match TapeWriter::resume_on(sink, super::options(aligned)) {
        Ok((w, resumed)) => check_gone_on(w, &resumed, &bytes, aligned),
        Err(_) => assert_eq!(
            tape.to_vec().expect("the bytes"),
            bytes,
            "a refused resume leaves the bytes"
        ),
    }
}

/// The writer `w` resumed on `hurt` goes on: every byte kept stays, the next close finds the rows of every track, and
/// the piece opens again, reading nothing before that close where its head reads.
fn check_gone_on(mut w: TapeWriter<MemSink>, resumed: &Resumed, hurt: &[u8], aligned: bool) {
    append(&mut w, &defs(Some(resumed)), 100, 2);
    let (out, _) = close(w);
    let kept = usize::try_from(resumed.kept_bytes).expect("a length within the bytes");
    assert_eq!(out[..kept], hurt[..kept], "no byte kept moves");
    for lost in &resumed.lost_ends {
        assert!(lost.bytes.start < lost.bytes.end, "a hole has bytes");
        assert!(
            lost.bytes.end <= resumed.kept_bytes,
            "a hole lies in the bytes kept"
        );
    }
    let r = TapeReader::open(&out[..]).expect("a closed piece opens");
    let p = &r.pieces()[0];
    assert!(p.is_closed(), "closed whole");
    assert!(!p.rows_lost, "the close finds every row");
    let (_, again) = reopen(&out, aligned).expect("a closed piece opens again");
    // a piece whose head is lost is walked from its start each time
    let has_head = r.head(0).is_ok_and(|h| h.head.is_some());
    assert!(
        !has_head || again.lost_ends.is_empty(),
        "nothing before a full close is read"
    );
}
