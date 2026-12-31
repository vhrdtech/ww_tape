//! An older end of a piece closed, written on and closed again, lost in the middle (WRITE-2): a resume goes on past it
//! where the blocks behind prove that they are the piece's, names the bytes, and keeps what they may have held unknown,
//! through every later close. Anything less is refused, the bytes as they were.

use std::ops::Range;

use ww_tape::piece::{APPEND_HEAD_LEN, TAIL_LEN};
use ww_tape::{
    Block, BlockKind, BlockWriter, ChainOptions, ClockNum, ClockTime, Definitions, Describe,
    DescribeError, IndexPolicy, ItemNum, Layout, MemSink, MissingProof, ResumeError, Resumed, Slot,
    SyncPolicy, TapeReader, TapeSink, TapeWriter, TrackNum, WriteError, WriterOptions,
};

use ww_tape_mux::{MuxError, MuxOptions, TapeMux};

use crate::definitions::{CLOCK, clock, hold, state, track};
use crate::gap_resume::Refusing;
use crate::keyed::keyed;
use crate::mux::{define_batch, items_of, send_chunk};
use crate::mux_multi::{pieces, plant};
use crate::pieces::{chunk, column, records};
use crate::resume::head;

/// Events tracks of the piece: with as many, a close after the first holds the rows changed alone.
const TRACKS: u32 = 40;
/// The unit a disk loses.
const SECTOR: usize = 512;
/// Items in a chunk of [chunk].
const ITEMS: u64 = 50;

/// The piece's definitions: `tracks` events tracks, a keyed and a plain state track.
fn defs_of(tracks: u32) -> Definitions {
    let mut defs = Definitions::new();
    hold(&mut defs, &batch(tracks)).unwrap();
    defs
}

fn batch(tracks: u32) -> Vec<Describe<'static>> {
    let mut batch = vec![clock(CLOCK)];
    batch.extend((1..=tracks).map(|n| track(n, CLOCK)));
    batch.extend([keyed(tracks + 1), state(tracks + 2)]);
    batch
}

/// The options of a piece in `layout`, with a checkpoint about every `checkpoint` bytes.
fn options(layout: Layout, checkpoint: u64) -> WriterOptions {
    let index = IndexPolicy {
        bytes: exact_units::Bytes::new(checkpoint),
        ..IndexPolicy::default()
    };
    WriterOptions {
        sync: SyncPolicy::None,
        layout,
        index,
        ..WriterOptions::default()
    }
}

/// Bytes between checkpoints: none in a round, and one or more.
const FAR: u64 = 64 << 20;
const NEAR: u64 = 512;

/// A piece written in rounds, closed after each.
#[derive(Clone)]
struct Story {
    bytes: Vec<u8>,
    tracks: u32,
    options: WriterOptions,
    /// The chunks written of tracks 1 to 3
    chunks: [u64; 3],
    /// The newest round, whose number the state items hold
    round: u64,
}

/// Where each good block of `bytes` starts, damage and pads passed over byte by byte, then their end.
fn boundaries(bytes: &[u8]) -> Vec<usize> {
    let (mut out, mut at) = (vec![], 0);
    while at < bytes.len() {
        match Block::read(&bytes[at..]) {
            Ok(b) => {
                out.push(at);
                at += b.bytes().len();
            }
            Err(_) => at += 1,
        }
    }
    out.push(at);
    out
}

/// The good blocks of `kind` among [boundaries].
fn blocks_of(bytes: &[u8], kind: BlockKind) -> Vec<usize> {
    let mut out = boundaries(bytes);
    out.pop();
    out.retain(|at| Block::read(&bytes[*at..]).unwrap().kind == kind);
    out
}

/// Write a record on track `t`, so that its row fills the pages of a full close.
fn record(w: &mut TapeWriter<MemSink>, defs: &Definitions, t: u32) {
    let mut buf = [0u8; 256];
    let c = ClockNum::new(CLOCK);
    let mut b = BlockWriter::new(&mut buf, BlockKind::Records, w.next_id(), &[c]).unwrap();
    b.push(TrackNum::new(t), ClockTime::new(c, 0), &[&[7; 30]])
        .unwrap();
    let len = b.finish();
    w.write_block(defs, &buf[..len]).unwrap();
}

type Resumption = Result<(TapeWriter<MemSink>, Resumed), WriteError<ww_tape::MemError>>;

fn resume(bytes: &[u8], options: &WriterOptions) -> Resumption {
    let mut sink = MemSink::new();
    sink.write_all(bytes).unwrap();
    TapeWriter::resume_on(sink, options.clone())
}

impl Story {
    /// A piece closed once, then written on and closed `appends` times.
    fn new(tracks: u32, appends: u64, layout: Layout) -> Self {
        Self::with(tracks, appends, options(layout, FAR))
    }

    /// [Self::new], a checkpoint in every round.
    fn near(tracks: u32, appends: u64, layout: Layout) -> Self {
        Self::with(tracks, appends, options(layout, NEAR))
    }

    fn with(tracks: u32, appends: u64, options: WriterOptions) -> Self {
        let defs = defs_of(tracks);
        let mut w = TapeWriter::create_on(MemSink::new(), SyncPolicy::None);
        w.set_layout(options.layout).unwrap();
        w.set_index_policy(options.index).unwrap();
        w.begin_piece(&crate::resume::head(), &[]).unwrap();
        for t in 0..3 {
            let (head, starts) = chunk(t, 0);
            w.write_chunk(&defs, &head, &column(&starts)).unwrap();
        }
        for n in 1..=tracks {
            record(&mut w, &defs, n);
        }
        let mut story = Self {
            bytes: Vec::new(),
            tracks,
            options,
            chunks: [1; 3],
            round: 0,
        };
        story.states(&mut w);
        w.write_block(&defs, &records(w.next_id(), 0)).unwrap();
        story.close(w);
        for _ in 0..appends {
            let mut w = resume(&story.bytes, &story.options).unwrap().0;
            story.append(&mut w);
            story.close(w);
        }
        story
    }

    fn close(&mut self, w: TapeWriter<MemSink>) {
        let tape = w.sink().tape();
        w.close().unwrap();
        self.bytes = tape.to_vec().unwrap();
    }

    /// The keyed state track, and the plain one.
    fn state_tracks(&self) -> (TrackNum, TrackNum) {
        (
            TrackNum::new(self.tracks + 1),
            TrackNum::new(self.tracks + 2),
        )
    }

    fn defs(&self) -> Definitions {
        defs_of(self.tracks)
    }

    fn states<S: TapeSink>(&self, w: &mut TapeWriter<S>) {
        let item = self.round.to_le_bytes();
        let (keyed, plain) = self.state_tracks();
        let ticks = i64::try_from(self.round).unwrap() + 1;
        w.put(&self.defs(), plain, ticks, &item).unwrap();
        w.put_key(&self.defs(), keyed, ticks, b"/a", &item).unwrap();
    }

    /// A round: a chunk of track 1 or 2 in turn, new state items, a block of records.
    fn append<S: TapeSink>(&mut self, w: &mut TapeWriter<S>) {
        self.round += 1;
        self.write_chunk(w, usize::try_from(self.round % 2).unwrap());
        self.states(w);
        w.write_block(&self.defs(), &records(w.next_id(), 5))
            .unwrap();
    }

    /// The next chunk of track `t` + 1, its number stated where the writer doesn't know it.
    fn write_chunk<S: TapeSink>(&mut self, w: &mut TapeWriter<S>, t: usize) {
        let defs = self.defs();
        let number = TrackNum::new(u32::try_from(t).unwrap() + 1);
        let k = self.chunks[t];
        if !w.next_item_proven(&defs, number) {
            w.accept_next_item(&defs, number, ItemNum::new(k * ITEMS))
                .unwrap();
        }
        let (head, starts) = chunk(u64::try_from(t).unwrap(), k);
        w.write_chunk(&defs, &head, &column(&starts)).unwrap();
        self.chunks[t] += 1;
    }

    /// Where each end but the last lies: from its final index to the end of the append head behind it.
    fn older_ends(&self) -> Vec<Range<usize>> {
        let bounds = boundaries(&self.bytes);
        let kind = |at: usize| Block::read(&self.bytes[at..]).ok().map(|b| b.kind);
        let mut out = vec![];
        for head in blocks_of(&self.bytes, BlockKind::AppendHead) {
            let mut from = head;
            for at in bounds.iter().rev().filter(|b| **b < head) {
                match kind(*at) {
                    Some(BlockKind::Tail | BlockKind::Close | BlockKind::Index) => from = *at,
                    _ => break,
                }
            }
            out.push(from..head + APPEND_HEAD_LEN);
        }
        out
    }

    /// The story as far as the first `kept` bytes tell it: what a resume cut off is no part of the piece.
    fn up_to(&self, kept: usize) -> Self {
        let mut out = self.clone();
        out.chunks = [0; 3];
        for at in boundaries(&self.bytes).into_iter().filter(|b| *b < kept) {
            let Ok(b) = Block::read(&self.bytes[at..]) else {
                continue;
            };
            if let Some(c) = b.chunk().filter(|_| !b.is_repeat()) {
                out.chunks[c.head().track_number.get() as usize - 1] += 1;
            }
        }
        let r = TapeReader::open(&self.bytes[..]).unwrap();
        let slot = Slot::State {
            track: self.state_tracks().1,
        };
        let item = r.state_at(0, slot, kept as u64).unwrap().item;
        out.round = item.map_or(0, |s| u64::from_le_bytes(s.item[..].try_into().unwrap()));
        out
    }

    /// The bytes with `lost` blank, cut at `end`.
    fn hurt(&self, lost: &Range<usize>, end: usize) -> Vec<u8> {
        let mut out = self.bytes[..end].to_vec();
        let to = lost.end.min(end);
        out[lost.start.min(to)..to].fill(0);
        out
    }

    /// Where the bytes end when the last tail is torn.
    fn torn(&self) -> usize {
        self.bytes.len() - TAIL_LEN + 40
    }

    /// No item number the writer calls known is one given before, and an unknown one is refused.
    fn check_numbers(&self, w: &mut TapeWriter<MemSink>, what: &str) -> Vec<u32> {
        let defs = self.defs();
        let mut unproven = vec![];
        for (t, chunks) in (0u32..).zip(self.chunks) {
            let number = TrackNum::new(t + 1);
            let next = w.next_item(&defs, number);
            if w.next_item_proven(&defs, number) {
                assert_eq!(next.get(), chunks * ITEMS, "track {number}: {what}");
                continue;
            }
            unproven.push(t + 1);
            let (head, starts) = chunk(u64::from(t), next.get() / ITEMS);
            let refused = w.write_chunk(&defs, &head, &column(&starts));
            assert!(
                matches!(
                    refused,
                    Err(WriteError::Describe(DescribeError::ItemsUnproven { .. }))
                ),
                "track {number}: {refused:?}: {what}"
            );
        }
        unproven
    }

    /// The newest items of the piece are found in `bytes`, or a newer one is said to be possible.
    fn check_states(&self, bytes: &[u8], what: &str) -> bool {
        let r = TapeReader::open(bytes).unwrap();
        assert_eq!(r.pieces().len(), 1, "{what}");
        let want = self.round.to_le_bytes();
        let (keyed, plain) = self.state_tracks();
        let plain = r
            .state_at(0, Slot::State { track: plain }, u64::MAX)
            .unwrap();
        let is_new = plain.item.as_ref().is_some_and(|s| s.item == want);
        assert!(
            is_new || !plain.is_whole(),
            "an older item told as the newest: {what}"
        );
        let keys = r.keys_at(0, keyed, b"", u64::MAX).unwrap();
        let is_new = keys
            .items
            .values()
            .any(|s| s.keyed().unwrap().value == Some(&want[..]));
        assert!(
            is_new || !keys.is_whole(),
            "an older key told as whole: {what}"
        );
        plain.is_whole() && keys.is_whole()
    }
}

/// Resume `hurt`, then three times more: close with a chunk of track 1 written, open again. What is known is right each time,
/// what is unknown stays so, no byte kept changes, and the reader names the bytes. None when the resume refuses,
/// its bytes as they were.
fn goes_on(story: &Story, hurt: &[u8], what: &str) -> Option<Resumed> {
    let mut sink = MemSink::new();
    sink.write_all(hurt).unwrap();
    let tape = sink.tape();
    let (mut w, first) = match TapeWriter::resume_on(sink, story.options.clone()) {
        Ok(r) => r,
        Err(WriteError::Resume(
            ResumeError::GoodBlockAfterCut { .. } | ResumeError::Damaged { .. },
        )) => {
            assert_eq!(tape.to_vec().unwrap(), hurt, "a byte moved: {what}");
            return None;
        }
        Err(e) => panic!("{what}: {e}"),
    };
    let kept = usize::try_from(first.kept_bytes).unwrap();
    let mut story = story.up_to(kept);
    let mut unproven = story.check_numbers(&mut w, what);
    let listed: Vec<u32> = first.items_unproven.iter().map(|n| n.get()).collect();
    assert!(unproven.iter().all(|n| listed.contains(n)), "{what}");
    for round in 0..3 {
        let what = format!("{what}, close {round}");
        if round == 1 {
            story.write_chunk(&mut w, 0);
            unproven.retain(|n| *n != 1);
        } else {
            w.write_block(&story.defs(), &records(w.next_id(), 9))
                .unwrap();
        }
        let before = w.sink().tape().to_vec().unwrap();
        story.close(w);
        assert!(
            story.bytes.starts_with(&hurt[..kept]),
            "a byte moved: {what}"
        );
        assert!(story.bytes.starts_with(&before), "a byte moved: {what}");
        story.check_states(&story.bytes, &what);
        let r = TapeReader::open(&story.bytes[..]).unwrap();
        assert!(
            !r.pieces()[0].rows_lost,
            "the close holds every row: {what}"
        );
        if !first.lost_ends.is_empty() {
            // a stretch the blocks around explain is no lost one: the check alone tells of it
            assert!(
                !r.lost_stretches(0).unwrap().is_empty() || !r.verify(0).unwrap().holds,
                "the bytes aren't named: {what}"
            );
        }
        let (next, again) = resume(&story.bytes, &story.options).unwrap();
        w = next;
        assert!(again.lost_ends.is_empty(), "read past a full close: {what}");
        let still = story.check_numbers(&mut w, &what);
        assert_eq!(still, unproven, "{what}");
    }
    Some(first)
}

/// Whether the bytes `ends` name cover what of `lost` isn't covered by a close lost alone.
fn names(resumed: &Resumed, lost: &Range<usize>) -> bool {
    let lost = lost.start as u64..lost.end as u64;
    let meets = |r: &Range<u64>| r.start < lost.end && lost.start < r.end;
    resumed.lost_ends.iter().any(|e| meets(&e.bytes)) || resumed.lost_close.iter().any(meets)
}

/// The parts of the end `end` (from its final index to its append head) a sector or a part of one may take.
fn parts(story: &Story, end: &Range<usize>) -> Vec<(&'static str, Range<usize>)> {
    let head = end.end - APPEND_HEAD_LEN;
    let tail = head - TAIL_LEN;
    let close = *blocks_of(&story.bytes, BlockKind::Close)
        .iter()
        .rfind(|c| **c < tail)
        .unwrap();
    vec![
        ("index", end.start..close),
        ("close", close..tail),
        ("tail", tail..head),
        ("append head", head..end.end),
        ("close and tail", close..head),
        ("tail and append head", tail..end.end),
        ("close to append head", close..end.end),
        ("the whole end", end.clone()),
    ]
}

/// Behind a last close that is whole and rests on the ones lost, any part of one or both older ends is gone on past:
/// the bytes are named, no block of data is missing, and every number and item stays known.
#[test]
fn a_lost_older_end_before_a_whole_close_is_gone_on_past() {
    for appends in [1, 2, 3] {
        let story = Story::new(TRACKS, appends, Layout::UNALIGNED);
        let whole = story.bytes.len();
        let short = TapeReader::open(&story.bytes[..]).unwrap().pieces()[0]
            .close
            .as_ref()
            .is_some_and(|(c, _)| c.short.is_some());
        assert!(short, "the last close holds the rows changed alone");
        let ends = story.older_ends();
        assert_eq!(ends.len() as u64, appends);
        for (k, end) in ends.iter().enumerate() {
            for (name, lost) in parts(&story, end) {
                let what = format!("{appends} appends, {name} of end {k}");
                let r = goes_on(&story, &story.hurt(&lost, whole), &what)
                    .unwrap_or_else(|| panic!("refused: {what}"));
                assert_eq!(r.items_unproven, [], "{what}");
                for e in &r.lost_ends {
                    assert_eq!(e.blocks, Some(0), "{what}: {e:?}");
                }
                // with every close whole the last one finds all rows, and nothing before it is read
                let is_read = name.contains("close") || name.contains("whole");
                assert_eq!(names(&r, &lost), is_read, "{what}: {r:?}");
            }
        }
        // both at once
        let mut hurt = story.bytes.clone();
        for end in &ends {
            let lost = &parts(&story, end)[6].1;
            hurt[lost.clone()].fill(0);
        }
        let r = goes_on(&story, &hurt, "every older end").expect("each is proven");
        assert_eq!(r.lost_ends.len(), ends.len());
    }
}

/// Each sector lost in turn, the last end whole or its tail torn, in pieces of few and many tracks, packed and
/// aligned, with gaps and without: whatever the resume says holds, and a sector that takes no more than an older end
/// before a whole close is never refused. How many resumes don't know the next item number of a track.
fn each_sector(story: &Story, unit: usize) -> usize {
    let ends = story.older_ends();
    let (mut on, mut refused, mut unproven) = (0, 0, 0);
    for end in [story.bytes.len(), story.torn()] {
        for from in (0..end).step_by(unit) {
            let lost = from..from + unit;
            let what = format!("{} tracks, {lost:?} of {end}", story.tracks);
            let r = goes_on(story, &story.hurt(&lost, end), &what);
            let is_end = ends.iter().any(|e| e.start <= from && lost.end <= e.end);
            assert!(
                r.is_some() || !is_end || end < story.bytes.len(),
                "refused: {what}"
            );
            match r {
                Some(r) => {
                    on += 1;
                    unproven += usize::from(!r.items_unproven.is_empty());
                }
                None => refused += 1,
            }
        }
    }
    assert!(on > refused, "{on} gone on, {refused} refused");
    unproven
}

#[test]
fn each_sector_of_a_piece_of_many_tracks_lost() {
    each_sector(&Story::new(TRACKS, 1, Layout::UNALIGNED), SECTOR);
    each_sector(&Story::new(TRACKS, 2, Layout::UNALIGNED), SECTOR);
}

#[test]
fn each_page_of_a_piece_of_many_tracks_lost() {
    let unproven = each_sector(&Story::new(TRACKS, 3, Layout::UNALIGNED), 8 * SECTOR);
    assert!(unproven > 0, "a page takes an end and the chunk behind it");
}

#[test]
fn each_sector_of_a_piece_of_few_tracks_lost() {
    each_sector(&Story::new(9, 2, Layout::UNALIGNED), SECTOR);
}

#[test]
fn each_sector_of_an_aligned_piece_lost() {
    each_sector(&Story::new(TRACKS, 2, Layout::ALIGNED), SECTOR);
}

#[test]
fn each_sector_of_pieces_with_gaps_lost() {
    for layout in crate::gap_resume::layouts() {
        each_sector(&Story::new(TRACKS, 2, layout), SECTOR);
    }
}

#[test]
fn each_sector_of_a_piece_of_many_checkpoints_lost() {
    each_sector(&Story::near(9, 2, Layout::UNALIGNED), SECTOR);
    each_sector(&Story::near(TRACKS, 2, Layout::UNALIGNED), SECTOR);
}

#[test]
fn each_sector_of_pieces_with_gaps_and_checkpoints_lost() {
    for layout in crate::gap_resume::layouts() {
        each_sector(&Story::near(TRACKS, 2, layout), SECTOR);
    }
}

/// The good blocks of `kind` of `story` in `range`.
fn within(story: &Story, kind: BlockKind, range: Range<usize>) -> Vec<usize> {
    let mut all = blocks_of(&story.bytes, kind);
    all.retain(|at| range.contains(at));
    all
}

/// From the close of end `end` to the end of the append head behind it.
fn close_to_head(story: &Story, end: &Range<usize>) -> Range<usize> {
    parts(story, end)[6].1.clone()
}

/// The proof a resume of `hurt` misses.
fn missing(story: &Story, hurt: &[u8]) -> MissingProof {
    let mut sink = MemSink::new();
    sink.write_all(hurt).unwrap();
    let tape = sink.tape();
    match TapeWriter::resume_on(sink, story.options.clone()) {
        Err(WriteError::Resume(ResumeError::GoodBlockAfterCut { missing, .. })) => {
            assert_eq!(tape.to_vec().unwrap(), hurt, "a byte moved");
            missing
        }
        other => panic!("{:?}", other.map(|(_, r)| r)),
    }
}

/// With the last tail torn, the append head behind the lost close and tail proves that the piece goes on.
#[test]
fn an_append_head_proves_the_end_before_it() {
    let story = Story::new(TRACKS, 2, Layout::UNALIGNED);
    for (k, end) in story.older_ends().iter().enumerate() {
        let lost = &parts(&story, end)[4].1;
        let what = format!("end {k}");
        let r = goes_on(&story, &story.hurt(lost, story.torn()), &what).expect("proven");
        assert_eq!(r.lost_ends.len(), 1, "{what}: {r:?}");
        assert_eq!(r.lost_ends[0].blocks, Some(0), "{what}");
        assert_eq!(r.items_unproven, [], "{what}");
    }
}

/// With the append head lost too, the first index block behind it proves the same, while the resume keeps it; each
/// hole needs a proof of its own, and the refusal says what is missing.
#[test]
fn every_hole_needs_a_proof_of_its_own() {
    let story = Story::near(TRACKS, 2, Layout::UNALIGNED);
    let ends = story.older_ends();
    let last = *blocks_of(&story.bytes, BlockKind::Close).last().unwrap();
    let mut both = story.bytes[..story.torn()].to_vec();
    for end in &ends {
        both[close_to_head(&story, end)].fill(0);
    }
    let r = goes_on(&story, &both, "both").expect("both are proven");
    assert_eq!(r.lost_ends.len(), 2, "{r:?}");

    let behind = |end: &Range<usize>, to: usize| within(&story, BlockKind::Index, end.end..to);
    // the first index block behind the second hole lost: the next points back at it
    let checks = behind(&ends[1], last);
    let mut broken = both.clone();
    broken[checks[0]..checks[0] + 64].fill(0);
    assert_eq!(missing(&story, &broken), MissingProof::IndexChain);
    // none behind it
    let first = &both[..checks[0]];
    assert_eq!(missing(&story, first), MissingProof::NoPlace);
    // none behind the first hole before the second end, whose tail is lost too and whose append head names an end
    // elsewhere
    let mut elsewhere = story.hurt(&close_to_head(&story, &ends[0]), story.torn());
    elsewhere[parts(&story, &ends[1])[2].1.clone()].fill(0);
    for at in behind(&ends[0], ends[1].end) {
        elsewhere[at..at + 64].fill(0);
    }
    assert_eq!(missing(&story, &elsewhere), MissingProof::AppendHead);

    // the final index of the torn end proves nothing: a resume cuts it off
    let far = Story::new(TRACKS, 1, Layout::UNALIGNED);
    let end = close_to_head(&far, &far.older_ends()[0]);
    let hurt = far.hurt(&end, far.torn());
    assert_eq!(missing(&far, &hurt), MissingProof::TornEnd);

    // no damage: the blocks of an append without its append head
    let mut stray = far.bytes[..end.end - APPEND_HEAD_LEN].to_vec();
    stray.extend_from_slice(&far.bytes[end.end..far.torn()]);
    assert_eq!(missing(&far, &stray), MissingProof::NoDamage);
}

/// A tape carried in an item, a copy of this very piece with its closes, append heads and index blocks, in the hole and
/// right behind it: it proves nothing, and none of its blocks is taken for one of the piece.
#[test]
fn a_tape_carried_in_the_damage_proves_nothing() {
    let mut story = Story::near(9, 1, Layout::UNALIGNED);
    let inner = Story::near(9, 2, Layout::UNALIGNED).bytes;
    let from = story.bytes.len();
    let mut w = resume(&story.bytes, &story.options).unwrap().0;
    let plain = story.state_tracks().1;
    w.put(&story.defs(), plain, 2, &inner).unwrap();
    story.append(&mut w);
    story.close(w);
    let copy = story
        .bytes
        .windows(inner.len())
        .rposition(|b| b == inner)
        .unwrap();
    let copy = copy..copy + inner.len();
    let block = boundaries(&story.bytes)
        .into_iter()
        .rfind(|b| *b < copy.start)
        .unwrap();
    assert!(block >= from, "the item is in the append");
    let end = close_to_head(&story, &story.older_ends()[1]);
    // the end lost with the head of the item's block, the copy good behind; and with the copy's first blocks too
    let inside = copy.start + inner.len() / 2;
    for to in [copy.start, inside] {
        let lost = end.start..to;
        let what = format!("lost to {to}");
        for size in [story.bytes.len(), story.torn()] {
            let r = goes_on(&story, &story.hurt(&lost, size), &what).expect("proven behind it");
            let carried = |at: u64| copy.contains(&(at as usize));
            assert!(!r.entries.iter().any(|e| carried(e.offset)), "{what}");
            assert!(!r.lost_ends.is_empty(), "{what}");
        }
        // nothing of the piece behind the copy but its last block of data
        let index = within(&story, BlockKind::Index, copy.end..story.bytes.len())[0];
        let hurt = story.hurt(&lost, index);
        assert_eq!(missing(&story, &hurt), MissingProof::NoPlace, "{what}");
    }
}

/// A crash at any byte of what the writer adds after such a resume, its next close among it, leaves a piece that opens
/// again the same way: the numbers and items known are right, and no byte before moves.
fn crashes_again(story: &Story, hurt: &[u8]) {
    let (mut w, first) = resume(hurt, &story.options).unwrap();
    assert!(!first.lost_ends.is_empty(), "{first:?}");
    let kept = usize::try_from(first.kept_bytes).unwrap();
    let mut done = story.up_to(kept);
    done.append(&mut w);
    done.close(w);
    let hurt = std::mem::take(&mut done.bytes);
    // what the piece would hold without the damage
    done.bytes = [&story.bytes[..kept], &hurt[kept..]].concat();
    let mut ends = boundaries(&done.bytes);
    ends.retain(|at| *at >= kept);
    let near = ends.iter().flat_map(|at| [*at, at + 1, at + 40]);
    let cuts = near.chain((kept..done.bytes.len()).step_by(61));
    for cut in cuts.filter(|c| (kept..=done.bytes.len()).contains(c)) {
        let what = format!("cut at {cut}, resumed at {kept}");
        let r = goes_on(&done, &hurt[..cut], &what).expect("opens again");
        assert!(r.kept_bytes >= kept as u64, "a good block is cut: {what}");
    }
}

#[test]
fn a_crash_after_the_resume_opens_again() {
    let short = Story::new(TRACKS, 1, Layout::UNALIGNED);
    let end = close_to_head(&short, &short.older_ends()[0]);
    crashes_again(&short, &short.hurt(&end, short.bytes.len()));
    // the append head's proof, and an index block's
    let end = parts(&short, &short.older_ends()[0])[4].1.clone();
    crashes_again(&short, &short.hurt(&end, short.torn()));
    let near = Story::near(9, 1, Layout::UNALIGNED);
    let end = close_to_head(&near, &near.older_ends()[0]);
    crashes_again(&near, &near.hurt(&end, near.torn()));
}

/// An end lost with the block of data behind it: tracks no later block or row tells of have no known next number.
#[test]
fn an_item_number_lost_with_the_end_is_the_callers_to_state() {
    let story = Story::near(9, 2, Layout::UNALIGNED);
    let end = &story.older_ends()[0];
    let chunk = within(&story, BlockKind::Events, end.end..story.bytes.len())[0];
    let after = boundaries(&story.bytes)
        .into_iter()
        .find(|b| *b > chunk)
        .unwrap();
    let hurt = story.hurt(&(close_to_head(&story, end).start..after), story.torn());
    let hurt = {
        // no index names the lost chunk
        let mut hurt = hurt;
        for at in within(&story, BlockKind::Index, after..story.torn()) {
            if at > story.older_ends()[1].start {
                hurt[at..at + 64].fill(0);
            }
        }
        hurt
    };
    let what = "a chunk lost with the end";
    if let Some(r) = goes_on(&story, &hurt, what) {
        assert!(!r.lost_ends.is_empty(), "{r:?}");
    }
    // a whole last close tells every number, whatever is lost before it
    let hurt = story.hurt(&(end.start..after), story.bytes.len());
    let r = goes_on(&story, &hurt, what).expect("proven");
    assert_eq!(r.items_unproven, []);
}

/// A mux goes on past a lost end while one track's number is unknown: that track's chunk is refused and comes back to
/// its handle, the other tracks write on, and the number stated by the caller lets it write again (MUX-1).
#[test]
fn a_track_of_a_mux_waits_for_its_number_alone() {
    let story = Story::new(TRACKS, 3, Layout::UNALIGNED);
    let end = story.torn();
    let page = 8 * SECTOR;
    let mut waited = 0;
    for at in (0..end).step_by(page) {
        let hurt = story.hurt(&(at..at + page), end);
        let options = ChainOptions {
            writer: story.options.clone(),
            ..ChainOptions::default()
        };
        let mem = plant(&[], &hurt);
        let resumed = TapeMux::resume(
            mem.clone(),
            head().ident.owner,
            0,
            options,
            MuxOptions::default(),
        );
        let Ok((mux, resumed)) = resumed else {
            continue;
        };
        let numbers = [0usize, 1, 2].map(|t| TrackNum::new(u32::try_from(t).unwrap() + 1));
        for n in numbers {
            let asked = mux.next_item_proven(n);
            assert!(
                matches!(
                    asked,
                    Err(MuxError::Describe(DescribeError::UnknownTrack { .. }))
                ),
                "not defined again yet: {asked:?}"
            );
        }
        define_batch(&mux, &batch(TRACKS));
        let unproven = numbers.map(|n| resumed.items_unproven.contains(&n));
        for (n, unproven) in numbers.iter().zip(unproven) {
            assert_eq!(mux.next_item_proven(*n).unwrap(), !unproven, "page {at}");
        }
        if !unproven.contains(&true) || !unproven.contains(&false) {
            continue;
        }
        waited += 1;
        let senders = numbers.map(|n| mux.chunks(n).unwrap());
        for (t, s) in senders.iter().enumerate() {
            let (n, k) = (u64::try_from(t).unwrap(), story.chunks[t]);
            send_chunk(s, n, k).unwrap();
            let told = s.flush();
            if !unproven[t] {
                told.unwrap();
                continue;
            }
            assert!(
                matches!(
                    told,
                    Err(MuxError::Refused(WriteError::Describe(
                        DescribeError::ItemsUnproven { .. }
                    )))
                ),
                "page {at}: {told:?}"
            );
            let next = ItemNum::new(k * ITEMS);
            mux.accept_next_item(numbers[t], next).unwrap();
            assert!(mux.next_item_proven(numbers[t]).unwrap(), "page {at}");
            send_chunk(s, n, k).unwrap();
            s.flush().unwrap();
        }
        drop(senders);
        mux.close().unwrap();
        let written = pieces(&mem);
        for (t, k) in (0u64..).zip(story.chunks) {
            let last = items_of(&written, t).last().copied();
            assert_eq!(last, Some((k * ITEMS, ITEMS)), "track {}, page {at}", t + 1);
        }
    }
    assert!(waited > 0, "a page takes the last chunk of one track alone");
}

/// The last close holds the rows of every track: a resume reads nothing before it and names nothing, the check of the
/// piece does, also after the next close.
#[test]
fn a_full_last_close_leaves_the_older_end_to_the_check() {
    let story = Story::new(9, 1, Layout::UNALIGNED);
    let (close, _) = TapeReader::open(&story.bytes[..]).unwrap().pieces()[0]
        .close
        .clone()
        .unwrap();
    assert!(close.short.is_none(), "a full close");
    for (name, lost) in parts(&story, &story.older_ends()[0]) {
        let mut hurt = story.clone();
        hurt.bytes = story.hurt(&lost, story.bytes.len());
        let (mut w, r) = resume(&hurt.bytes, &story.options).unwrap();
        assert!(r.lost_ends.is_empty(), "{name}");
        hurt.append(&mut w);
        let before = hurt.bytes.clone();
        hurt.close(w);
        for bytes in [&before, &hurt.bytes] {
            let r = TapeReader::open(&bytes[..]).unwrap();
            assert!(!r.verify(0).unwrap().holds, "no damage told: {name}");
        }
    }
}

/// A hole that runs over an older end, the append behind it and what a crash tore there, up to the pad a resume wrote
/// on behind: in layouts with gaps, on a sink that refuses the cut.
#[test]
fn a_hole_that_ends_in_a_gap_is_gone_on_past() {
    for layout in crate::gap_resume::layouts() {
        let mut story = Story::near(TRACKS, 1, layout);
        let mut w = resume(&story.bytes, &story.options).unwrap().0;
        let from = story.bytes.len();
        let tape = w.sink().tape();
        w.write_block(&story.defs(), &records(w.next_id(), 7))
            .unwrap();
        let torn = tape.to_vec().unwrap().len() - 9;
        let mut sink = MemSink::new();
        sink.write_all(&tape.to_vec().unwrap()[..torn]).unwrap();
        let (mut w, r) = TapeWriter::resume_on(Refusing(sink), story.options.clone()).unwrap();
        let pad = usize::try_from(r.padded_to.expect("past the torn block")).unwrap();
        story.append(&mut w);
        let tape = w.sink().0.tape();
        w.close().unwrap();
        story.bytes = tape.to_vec().unwrap();
        let end = close_to_head(&story, &story.older_ends()[1]);
        assert!(end.end >= from, "the append before the gap");
        for to in [end.end, torn, pad] {
            for size in [story.bytes.len(), story.torn()] {
                let what = format!("{layout:?}, {} to {to} of {size}", end.start);
                let r = goes_on(&story, &story.hurt(&(end.start..to), size), &what);
                assert!(r.is_some() || size < story.bytes.len(), "refused: {what}");
            }
        }
    }
}

/// A piece release 0.32.0 closed three times, each sector lost in turn, the last tail whole and torn: gone on past
/// where its append heads prove the end, no byte before moved, or refused.
#[test]
fn a_piece_of_an_earlier_release_is_gone_on_in() {
    let old = std::fs::read(crate::short_closes::kept()).unwrap();
    let options = crate::reopened::options();
    let mut named = 0;
    for size in [old.len(), old.len() - TAIL_LEN + 40] {
        for from in (0..size).step_by(64) {
            let mut hurt = old[..size].to_vec();
            hurt[from..(from + 256).min(size)].fill(0);
            let Ok((w, r)) = resume(&hurt, &options) else {
                continue;
            };
            named += r.lost_ends.len();
            let kept = usize::try_from(r.kept_bytes).unwrap();
            let tape = w.sink().tape();
            w.close().unwrap();
            let done = tape.to_vec().unwrap();
            assert_eq!(done[..kept], hurt[..kept], "lost from {from} of {size}");
            let r = TapeReader::open(&done[..]).unwrap();
            assert!(!r.pieces()[0].rows_lost, "lost from {from} of {size}");
        }
    }
    assert!(named > 0, "an older end is named");
}
