//! Index blocks: where the blocks of a tape piece are, without a scan.
//!
//! An index block ([BlockKind::Index]) is a checkpoint: it lists every block placed since the previous index block
//! of the piece, chunk, summary and record blocks alike, and points back at that previous one, so the
//! chain from the newest checkpoint reaches every block. A writer places one every few MiB ([IndexPolicy]); after a
//! crash a reader finds the newest one from the end of the file and scans only the stretch after it. At the close
//! a **final** index lists every block of the piece again, sorted by track, with a directory of tracks in its head:
//! a reader of one track out of thousands reads the head and that track's entries, each list checked by its own CRC.
//!
//! A final index cuts each track's list into **pages** of a few entries, as many as its head says
//! ([IndexPolicy::page_entries]), and holds one row per page between its head and its entries ([PageRow]): the CRC of
//! the page's entries and the range of their items, ticks and range relation. A reader of a stretch of a track reads
//! the head, that track's rows, checked by the CRC its list holds ([IndexBlock::page_rows]), then only the pages whose
//! rows touch the stretch, each checked by its row ([IndexBlock::page_entries]). A reader of one whole track reads
//! no row. The rows, not the order of the entries, say which pages hold a range: a track's entries are in file order,
//! and a series' chunks may come out of sample order. The row's fields are read from every entry's bytes alike, whatever its kind: a state
//! record's entry holds its item hash where a chunk's holds its ticks.
//!
//! A final index also states, for each series track it lists, the **stretches** of its chunks of level 0: each run of
//! samples on one grid at one scale ([StretchRow]). A reader takes a chunk's grid from them without
//! reading its head ([IndexBlock::list_stretches]).
//!
//! Offsets are counted from the start of the piece (its [piece head](crate::piece), or where its writer started), so
//! a piece keeps its index when pieces are concatenated. The block header's count is the number of entries; bytes
//! 28..32 hold a CRC of the head, and the body starts with where the entries start, as in a chunk block:
//!
//! ```text
//! off size field
//!  24 u32  session tag, as in every block
//!  28 u32  head CRC: CRC-32C over bytes 0..28, then 32..the directory's end
//!  32 u32  entries offset from the block start
//!  36 u32  tracks n in the directory, 0 in a checkpoint
//!  40 u64  self offset: where this block starts in the piece
//!  48 u64  previous index block of the piece (a checkpoint's previous checkpoint, a final block's previous final
//!          block), u64::MAX for none
//!  56 u8   kind: 0 checkpoint, 1 final (entries sorted by track id, then offset, state records of one block in
//!          block order; a directory of tracks, its page rows and stretch rows follow); another is a later kind
//!  57 u8   flags: none yet, 0; a reader ignores the bits it doesn't know
//!  58 u16  entry length, ENTRY_LEN (120) or more
//!  60 u32  paged only: entries per page p, 1 to INDEX_PAGE_ENTRIES_MAX; 0 in a checkpoint
//!  64 u16  where the directory starts, DIR_AT (72) or more
//!  66 u16  track length, TRACK_LEN (44) or more
//!  68 u16  page row length, PAGE_LEN (64) or more
//!  70 u16  stretch row length, STRETCH_LEN (64) or more
//!  72 ...  n × track: id u64, first entry u32, entry count u32, CRC-32C of its entries u32, first page u32, CRC-32C
//!          of its page rows u32, flags u32 (bit 0: its stretches are stated), first stretch u32, stretches u32,
//!          CRC-32C of its stretch rows u32
//!  ...     page rows: each track's ⌈count / p⌉ back to back in directory order. Page k of a track
//!          holds its entries k·p.. of its list, p of them, the last page the rest. A row (PageRow), over its entries:
//!            0 u32 CRC-32C of their bytes            4 u32 flags: bit 0 an entry has a range (bytes 48..64)
//!            8 u64 smallest first item              16 u64 largest end item (first item + items, saturating)
//!           24 i64 smallest first tick              32 i64 largest last tick
//!           40 i64 largest latest end
//!           48 u64 smallest low of a range (entry flag bit 1), else 0
//!           56 u64 largest high of a range, else 0
//!  ...     stretch rows: each track's back to back in directory order, ascending and
//!          apart, two rows of one grid and scale never touching. A row (StretchRow):
//!            0 u64 first item                      8 u64 end item
//!           16 i64 first tick of its first chunk   24 i64 last tick of its last chunk
//!           32 u64 grid index (at most first item) 40 i64 grid tick
//!           48 u8  scale length, at most STRETCH_SCALE_LEN_MAX   49 [15] scale bytes, zero past its length
//!  ...     entries, each:
//!            0 u64 offset of the block in the piece    8 u32 its length        12 u8 its block kind
//!           13 u8  summary or overview level (else 0) 14 u8 summary tree      15 u8 flags: bit 0 repeat, bit 1 range, bit 2 unhashed (no unit hash), bit 3 relation break (events chunk) or grid start (series chunk of level 0), bit 4 tile, bit 5 keyed, bit 6 deleted
//!           16 u64 track id (0: none)                 24 u32 track number      28 u32 0 (a state record's below)
//!           32 u64 first item number                  40 u64 items (samples, records)
//!           48 i64 first tick                         56 i64 last tick         64 i64 latest end
//!           72 u64 smallest value of the track's range relation in an events chunk (flag bit 1), else 0
//!           80 u64 its largest value, else 0
//!           72 u128 a grid chunk's or a tile summary's tile number (flag bit 4) in place of the range, else 0
//!           72 [16] a keyed state record's key id (flag bit 5) in place of the range, below
//!           88 [32] a chunk's unit hash, else 0
//! len-4 u32 CRC over bytes 0..len-4, as in every block
//! ```
//!
//! The head states how long its fixed part, an entry and each kind of row are. A writer writes the lengths above; a
//! later one may write longer rows, with fields of its own after these, and a reader reads each row by its first
//! bytes and skips the rest. Every entry flag at byte 15 must be understood: an unknown one refuses the entry. A
//! later flag a reader may ignore goes into a field past the entry's current length. A head stating a shorter length than above is refused ([IndexError::BadHead]). A CRC
//! covers the bytes as stored, the ones a reader skips too.
//!
//! A checkpoint has no directory: its entries start where the directory would. An index of a kind this build doesn't
//! know is [IndexError::UnknownKind], read before the rest of its head: a reader skips it, as it skips a block of a
//! kind it doesn't know, and takes the piece's blocks from its checkpoints or a scan. A close names the kind of the
//! final index it points at ([Close::final_unknown](crate::piece::Close::final_unknown)), so a reader opening a closed
//! piece knows it without reading that block.
//!
//! Record blocks of data have no track id, item numbers or ticks (their records may be on many tracks and clocks);
//! their entry says where they are and how many records they hold, under track id 0. A block of state records (a
//! block of definitions, its first record on track 0, or any block marked [FLAG_REPEAT](crate::FLAG_REPEAT)) gets
//! one entry per record instead, under [STATE_TRACK_ID], so a reader finds the item in force at a place, or an item
//! by its hash, without reading the blocks ([state](crate::state)):
//!
//! ```text
//!  13 u8  the record's slot: 0 a state track's record, else what it defines (DefinitionKind)
//!  15 u8  bit 0: the block is marked FLAG_REPEAT; bit 5: a keyed state record (its block of keyed puts, kind 16);
//!         bit 6: that record is a deletion
//!  24 u32 the state track, or the number the definition defines (a track's, a clock's, a map's from clock)
//!  28 u32 a map's to clock, a keyed record's key length (at most STATE_KEY_LEN_MAX), else 0
//!  32 u64 0, reserved for the record's item number       40 u64 0, reserved
//!  48 16 bytes the item's hash (ItemHash)                 64 i64 the record's time in ticks, 0 on track 0
//!  72 [8] a keyed record's key head: its first 8 bytes, zero past its end (KeyId), else 0
//!  80 u64 a keyed record's key hash: BLAKE3 of the key, its first 8 bytes, else 0
//! ```
//!
//! A keyed entry is a state record's of a block of keyed puts (kind 16), of level 0, marked repeated, without a range or a
//! tile, and every entry of kind 16 is keyed; a deletion is keyed.
//! Its key head holds zero past the key's length. An entry that breaks one of these is refused
//! ([IndexError::BadEntries]).
//!
//! A final index longer than [INDEX_LEN_MAX] is several final blocks, chained like checkpoints, each holding whole
//! tracks in ascending track id order.

use crate::TrackNum;
use crate::bytes::{file_u16, file_u32, le_u8, le_u32, le_u64};
use crate::chunk::u32_len;
use crate::grid::GRID_OVERVIEW_LEVELS_MAX;
use crate::piece::UnitHash;
use crate::state::{ItemHash, KeyId, Slot};
use crate::{
    Block, BlockError, BlockId, BlockKind, BoundError, CRC, CRC_LEN, ChunkHead, HEADER_LEN,
    MAX_BLOCK_LEN, VERSION, put_header,
};
use crate::{ItemNum, TrackId};

/// Bytes of one index entry this build writes, and the fewest it reads: the head states the length, and a reader
/// reads the first [ENTRY_LEN] bytes of a longer entry.
pub const ENTRY_LEN: usize = 120;

/// Where an entry's range ([IndexEntry::range]) or tile number ([IndexEntry::tile]) starts.
const ENTRY_RANGE_AT: usize = 72;
/// Where an entry's unit hash ([UnitHash]) starts.
const ENTRY_UNIT_AT: usize = 88;
/// Bytes of one track in a final index's directory this build writes, and the fewest it reads.
pub const TRACK_LEN: usize = 44;
/// Bytes of the fixed part of an index head (32..72), what this build writes and the fewest it reads.
pub const INDEX_FIXED_LEN: usize = 40;
/// Bytes of one page row of a final index ([PageRow]) this build writes, and the fewest it reads.
pub const PAGE_LEN: usize = 64;
/// Most entries in one page of a final index ([IndexPolicy::page_entries]): a reader refuses an index whose head says
/// more. A page of [ENTRY_LEN]-byte entries is then at most 7.5 MiB.
pub const INDEX_PAGE_ENTRIES_MAX: u32 = 1 << 16;
/// Default of [IndexPolicy::page_entries]: 64 entries, 7.5 KiB of entries.
pub const DEFAULT_PAGE_ENTRIES: exact_units::Count<exact_units::units::Entry, u32> =
    exact_units::Count::new(64);
/// Bytes at the start of an index block that say how long its head is ([IndexBlock::head_len]): the header and the
/// fixed part this build reads.
pub const HEAD_LEN_PREFIX: usize = HEADER_LEN + INDEX_FIXED_LEN;
/// Longest index block a writer makes (1 MiB) and a reader scanning back from the end of a file looks for.
pub const INDEX_LEN_MAX: usize = 1 << 20;
/// Most entries in a checkpoint index block.
pub const CHECKPOINT_ENTRIES_MAX: usize =
    (INDEX_LEN_MAX - HEADER_LEN - INDEX_FIXED_LEN - CRC_LEN) / ENTRY_LEN;
/// The track id the index lists state records under, one entry each: no track's identity hash, by convention (a
/// hash of all ones is as likely as any other, and would share the list).
pub const STATE_TRACK_ID: TrackId = TrackId::new(u64::MAX);
/// The track id the index lists record blocks of data under, one entry per block: no track's identity hash, by
/// convention, as [STATE_TRACK_ID].
pub const RECORDS_TRACK_ID: TrackId = TrackId::new(0);
/// Bit 0 of an entry's byte 15: the block is marked [FLAG_REPEAT](crate::FLAG_REPEAT).
const ENTRY_REPEAT: u8 = 1;
/// Entry flag: the entry carries the range of its chunk's range relation.
const ENTRY_RANGE: u8 = 2;
/// Entry flag: no unit hash was computed, set on each entry a writer of
/// [Integrity::CrcOnly](crate::Integrity::CrcOnly) or [Integrity::None](crate::Integrity::None) lists. The unit hash
/// field holds zero ([IndexEntry::unhashed]).
pub const ENTRY_UNHASHED: u8 = 4;
/// Entry flag: an events chunk marked [FLAG_RELATION_BREAK](crate::FLAG_RELATION_BREAK), a series chunk of level 0
/// marked [FLAG_GRID_START](crate::FLAG_GRID_START); on another entry it is refused.
const ENTRY_BREAK: u8 = 8;
/// Entry flag: the entry carries its grid chunk's tile number ([IndexEntry::tile]).
const ENTRY_TILE: u8 = 16;
/// Entry flag: a keyed state record, its key's id at bytes 72..88 ([IndexEntry::key]).
const ENTRY_KEYED: u8 = 32;
/// Entry flag: the keyed state record is a deletion ([IndexEntry::deleted]).
const ENTRY_DELETED: u8 = 64;
/// Entry flag bits this build knows; an entry with another set is refused ([IndexError::Invalid]). Every flag of
/// byte 15 must be understood; a flag a reader may ignore goes into a field past the entry's length.
const ENTRY_FLAGS_KNOWN: u8 = ENTRY_REPEAT
    | ENTRY_RANGE
    | ENTRY_UNHASHED
    | ENTRY_BREAK
    | ENTRY_TILE
    | ENTRY_KEYED
    | ENTRY_DELETED;
/// Where an entry's flag byte is.
const ENTRY_FLAGS_AT: usize = 15;
/// Offset that means none.
pub const NONE: u64 = u64::MAX;

/// Where an index head's kind byte is: 0 a checkpoint, 1 a final index.
const KIND_AT: usize = 56;
/// Bytes of the header before the head CRC (0..28).
const PRE_CRC_LEN: usize = 28;
/// Where the directory of an index this build writes starts, after the header and the fixed part: a checkpoint's
/// entries start there.
pub const DIR_AT: usize = HEADER_LEN + INDEX_FIXED_LEN;
/// Where the head states where its directory starts: the fixed part's end.
const DIR_AT_AT: usize = 64;
/// Where the head states the length of a track of its directory.
const TRACK_LEN_AT: usize = 66;
/// Where the head states the length of a page row.
const PAGE_LEN_AT: usize = 68;
/// Where the head states the length of a stretch row.
const STRETCH_LEN_AT: usize = 70;
/// Shortest block an entry may name: a header and a CRC.
const BLOCK_LEN_MIN: usize = HEADER_LEN + CRC_LEN;

/// Whether blocks of `kind` belong to the file structure (index, close, tail, piece head).
///
/// They carry the seq of the last counted block before them and take no part in the seq order, so seq stays the
/// producer's count of its own blocks.
///
/// A reader checks neither order nor gaps on them. Blocks marked [FLAG_REPEAT](crate::FLAG_REPEAT) are stamped the same
/// way.
pub fn is_structural(kind: BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::Index
            | BlockKind::Close
            | BlockKind::Tail
            | BlockKind::PieceHead
            | BlockKind::AppendHead
            | BlockKind::CloseSummary
    )
}

/// Where a block is in its piece and what it holds.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    /// Where the block starts, from the start of the piece.
    pub offset: u64,
    /// The whole block's length.
    pub len: u32,
    pub kind: BlockKind,
    /// A summary block's level, a grid chunk's overview level ([ChunkHead::level]), else 0.
    pub level: u8,
    /// A summary block's tree (1 events, 2 series, 3 bits, another a tree this build doesn't know), else 0.
    pub tree: u8,
    /// The track's identity hash ([TrackDef::id](crate::TrackDef::id)); [RECORDS_TRACK_ID] for record blocks of data,
    /// [STATE_TRACK_ID] for a state record.
    pub track_id: TrackId,
    /// Bytes 24..28 as written: a chunk's or summary's track number ([Self::track]), a state record's first slot
    /// number ([Self::state]), else 0.
    pub number: u32,
    /// A state record's second number ([IndexEntry::state]), else 0.
    pub second: u32,
    /// First item number (sample index) the block holds or covers.
    pub first_item: ItemNum,
    /// Items (samples) the block holds or covers; records of a record block.
    pub count: u64,
    pub first_tick: i64,
    pub last_tick: i64,
    pub latest_end: i64,
    /// The block is marked [FLAG_REPEAT](crate::FLAG_REPEAT).
    pub repeat: bool,
    /// The events chunk is marked [FLAG_RELATION_BREAK](crate::FLAG_RELATION_BREAK): its track's monotone relations
    /// start again, no order across its start.
    pub relation_break: bool,
    /// The series chunk of level 0 is marked [FLAG_GRID_START](crate::FLAG_GRID_START): its grid or scale isn't the
    /// one of its track and tile's newest chunk before it, or it comes out of sample order.
    pub grid_start: bool,
    /// A chunk's unit hash, which its track's hash takes in; [UnitHash::NONE] for other blocks, for an entry a
    /// reader made by a scan and for an [unhashed](Self::unhashed) entry.
    pub unit: UnitHash,
    /// Its writer computed no unit hash ([ENTRY_UNHASHED]): a piece below
    /// [Integrity::Full](crate::Integrity::Full).
    pub unhashed: bool,
    /// The smallest and the largest value of the chunk's range relation ([RelationIndex::Range](crate::RelationIndex::Range)),
    /// as its writer saw them; None for other blocks, a track without one, and an entry a reader made by a scan.
    pub range: Option<(u64, u64)>,
    /// The tile number of a grid chunk's tile coordinates ([TileLayout::pack](crate::TileLayout::pack)), as its
    /// writer packed them by the grid's definition; None for other blocks, a series chunk (no fixed axes) and an
    /// entry a reader made by a scan.
    pub tile: Option<u128>,
    /// A keyed state record's key ([Slot::Keyed]); None for every other entry.
    pub key: Option<KeyId>,
    /// The keyed state record is a deletion: it ends its key.
    pub deleted: bool,
}

/// What an index entry of a state record says, see the [module docs](self).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StateEntry {
    pub slot: Slot,
    pub hash: ItemHash,
    /// The record's time in ticks of its track's clock, 0 on track 0.
    pub ticks: i64,
    /// A keyed record that deletes its key.
    pub deleted: bool,
}

impl IndexEntry {
    /// The entries of the good block `block` at `offset` in its piece: one per record of a block of state records,
    /// else one ([Self::of_block]).
    #[cfg(feature = "alloc")]
    pub fn all_of_block(offset: u64, block: &Block<'_>) -> alloc::vec::Vec<Self> {
        let Some(e) = Self::of_block(offset, block) else {
            return alloc::vec::Vec::new();
        };
        if !block.kind.holds_records() || !block.body_known() {
            return alloc::vec![e];
        }
        let keyed = block.is_keyed();
        let mut buf = alloc::vec::Vec::new();
        let Ok(b) = block.decode(&mut buf) else {
            return alloc::vec![e];
        };
        if !b.is_repeat() && b.first_track() != Some(crate::RecordTrack::Definitions) {
            return alloc::vec![e];
        }
        let mut out = alloc::vec::Vec::new();
        for r in b.records() {
            // a record that doesn't read ends the block's records
            let Ok(r) = r else { break };
            let Some(slot) = Slot::of(r.track, r.item, keyed) else {
                continue;
            };
            let deleted = keyed && crate::KeyedItem::read(r.item).is_ok_and(|k| k.value.is_none());
            let state = StateEntry {
                slot,
                hash: ItemHash::of(r.item),
                ticks: r.at.map_or(0, |at| at.ticks),
                deleted,
            };
            out.push(e.with_state(&state));
        }
        out
    }

    #[cfg(feature = "alloc")]
    /// This entry of a block, listing the state record `s` in it.
    fn with_state(&self, s: &StateEntry) -> Self {
        let (level, number, second) = s.slot.code();
        let mut halves = [[0u8; 8]; 2];
        for (d, b) in halves.iter_mut().flatten().zip(s.hash.0) {
            *d = b;
        }
        let [a, b] = halves.map(i64::from_le_bytes);
        Self {
            level,
            tree: 0,
            track_id: STATE_TRACK_ID,
            number,
            second,
            first_item: ItemNum::new(0),
            count: 0,
            first_tick: a,
            last_tick: b,
            latest_end: s.ticks,
            key: match s.slot {
                Slot::Keyed { key, .. } => Some(key),
                _ => None,
            },
            deleted: s.deleted,
            ..*self
        }
    }

    #[cfg(feature = "alloc")]
    /// Whether `head` is the chunk this entry names: its kind, track id and number, first item and count. A chunk
    /// read by its entry is compared with it, so an entry pointed at another block reads as damaged, never as that
    /// block.
    pub(crate) fn names_chunk(&self, head: &ChunkHead) -> bool {
        self.kind == head.kind
            && self.track_id == head.track_id
            && self.number == head.track_number.get()
            && self.first_item == head.first_item
            && self.count == u64::from(head.count)
    }

    /// The state record this entry lists, None for an entry of a block.
    pub fn state(&self) -> Option<StateEntry> {
        if self.track_id != STATE_TRACK_ID || !self.kind.holds_records() {
            return None;
        }
        let mut hash = [0u8; crate::state::ITEM_HASH_LEN];
        let halves = self
            .first_tick
            .to_le_bytes()
            .into_iter()
            .chain(self.last_tick.to_le_bytes());
        for (d, s) in hash.iter_mut().zip(halves) {
            *d = s;
        }
        let hash = ItemHash(hash);
        Some(StateEntry {
            slot: Slot::from_code(self.level, self.number, self.second, hash, self.key)?,
            hash,
            ticks: self.latest_end,
            deleted: self.deleted,
        })
    }

    /// The entry of the good block `bytes` at `offset` in its piece; None for blocks an index doesn't list (index,
    /// close, tail, piece head and parity blocks). A block of state records is listed per record:
    /// [Self::all_of_block].
    pub fn of_block(offset: u64, block: &Block<'_>) -> Option<Self> {
        let bytes = block.bytes();
        // a Block is at most MAX_BLOCK_LEN long: its length fits a u32
        let len = u32::try_from(bytes.len()).ok()?;
        let mut e = Self {
            offset,
            len,
            kind: block.kind,
            level: 0,
            tree: 0,
            track_id: RECORDS_TRACK_ID,
            number: 0,
            second: 0,
            first_item: ItemNum::new(0),
            count: u64::from(block.record_count),
            first_tick: 0,
            last_tick: 0,
            latest_end: 0,
            repeat: false,
            relation_break: false,
            grid_start: false,
            unit: UnitHash::NONE,
            unhashed: false,
            range: None,
            tile: None,
            key: None,
            deleted: false,
        };
        match block.kind {
            BlockKind::Index
            | BlockKind::Close
            | BlockKind::Tail
            | BlockKind::PieceHead
            | BlockKind::AppendHead
            | BlockKind::CloseSummary
            | BlockKind::Parity => return None,
            BlockKind::Events | BlockKind::Series => {
                if let Some(c) = block.chunk() {
                    return Self::of_chunk(offset, bytes.len(), &c.head()).map(|e| Self {
                        relation_break: c.relation_break(),
                        grid_start: c.grid_start(),
                        ..e
                    });
                }
            }
            BlockKind::Summary | BlockKind::TileSummary => {
                if let Some(h) = block.summary_head() {
                    e.track_id = h.track_id;
                    e.number = h.track_number.get();
                    e.tree = h.tree.to_u8();
                    e.level = h.level;
                    e.first_item = h.first_item;
                    e.count = h.items;
                    e.first_tick = h.first_tick;
                    e.last_tick = h.last_tick;
                    e.latest_end = h.latest_end;
                } else if let Some(tree) = block.summary_tree() {
                    // a tree this build doesn't know: listed with its byte and no track, for a later reader
                    e.tree = tree;
                }
            }
            BlockKind::Records | BlockKind::CodedRecords | BlockKind::KeyedPuts => {
                e.repeat = block.is_repeat();
            }
            BlockKind::Other(_) => {}
        }
        Some(e)
    }

    /// The entry of a chunk block of `len` bytes at `offset` with `head`; None when `len` is over [MAX_BLOCK_LEN].
    pub fn of_chunk(offset: u64, len: usize, head: &ChunkHead) -> Option<Self> {
        if len > MAX_BLOCK_LEN {
            return None;
        }
        Some(Self {
            offset,
            len: u32::try_from(len).ok()?,
            kind: head.kind,
            level: head.level,
            tree: 0,
            track_id: head.track_id,
            number: head.track_number.get(),
            second: 0,
            first_item: head.first_item,
            count: u64::from(head.count),
            first_tick: head.first_tick,
            last_tick: head.last_tick,
            latest_end: head.latest_end,
            repeat: false,
            relation_break: false,
            grid_start: false,
            unit: UnitHash::NONE,
            unhashed: false,
            range: None,
            tile: None,
            key: None,
            deleted: false,
        })
    }

    /// Where the entry goes in a final index: by track id, then offset. The state records of one block share both
    /// and keep their block order (a stable sort).
    pub(crate) fn order(&self) -> (TrackId, u64) {
        (self.track_id, self.offset)
    }

    /// Whether `next` may follow this entry in a final index: a later place, or the next state record of one block.
    pub(crate) fn precedes(&self, next: &Self) -> bool {
        self.order() < next.order()
            || (self.order() == next.order() && self.track_id == STATE_TRACK_ID)
    }

    /// The track of a chunk's or summary's entry; None for an entry of another block or a state record, and for a
    /// damaged entry naming track 0.
    pub fn track(&self) -> Option<TrackNum> {
        let block = matches!(
            self.kind,
            BlockKind::Events | BlockKind::Series | BlockKind::Summary | BlockKind::TileSummary
        );
        if block && self.track_id != STATE_TRACK_ID {
            TrackNum::try_new(self.number)
        } else {
            None
        }
    }

    /// Item numbers past the last one the block holds.
    pub fn end_item(&self) -> ItemNum {
        self.first_item.saturating_add(self.count)
    }

    fn encode(&self) -> [u8; ENTRY_LEN] {
        let mut out = [0u8; ENTRY_LEN];
        let fields = self
            .offset
            .to_le_bytes()
            .into_iter()
            .chain(self.len.to_le_bytes())
            .chain([
                self.kind.to_u8(),
                self.level,
                self.tree,
                (if self.repeat { ENTRY_REPEAT } else { 0 })
                    | (if self.range.is_some() { ENTRY_RANGE } else { 0 })
                    | (if self.tile.is_some() { ENTRY_TILE } else { 0 })
                    | (if self.relation_break || self.grid_start {
                        ENTRY_BREAK
                    } else {
                        0
                    })
                    | (if self.unhashed { ENTRY_UNHASHED } else { 0 })
                    | (if self.key.is_some() { ENTRY_KEYED } else { 0 })
                    | (if self.deleted { ENTRY_DELETED } else { 0 }),
            ])
            .chain(self.track_id.get().to_le_bytes())
            .chain(self.number.to_le_bytes())
            .chain(self.second.to_le_bytes())
            .chain(self.first_item.get().to_le_bytes())
            .chain(self.count.to_le_bytes())
            .chain(self.first_tick.to_le_bytes())
            .chain(self.last_tick.to_le_bytes())
            .chain(self.latest_end.to_le_bytes());
        for (d, s) in out.iter_mut().zip(fields) {
            *d = s;
        }
        if let Some((lo, hi)) = self.range {
            for (d, s) in out
                .iter_mut()
                .skip(ENTRY_RANGE_AT)
                .zip(lo.to_le_bytes().into_iter().chain(hi.to_le_bytes()))
            {
                *d = s;
            }
        }
        if let Some(tile) = self.tile
            && let Some(at) = out.get_mut(ENTRY_RANGE_AT..ENTRY_UNIT_AT)
        {
            at.copy_from_slice(&tile.to_le_bytes());
        }
        if let Some(key) = self.key {
            for (d, s) in out
                .iter_mut()
                .skip(ENTRY_RANGE_AT)
                .zip(key.head.into_iter().chain(key.hash.to_le_bytes()))
            {
                *d = s;
            }
        }
        if let Some(unit) = out.get_mut(ENTRY_UNIT_AT..ENTRY_LEN) {
            unit.copy_from_slice(&self.unit.0);
        }
        out
    }

    /// Read an entry from its first [ENTRY_LEN] bytes and check it, as every reader of an index does: its flags are known
    /// ([IndexError::Invalid]), an unhashed entry holds no unit hash, it names a block
    /// ([IndexError::BadEntries]), a range is a chunk's, its smallest value at most its largest, a tile number a series
    /// chunk's without a range, and bit 3 an events chunk's (a relation break) or a series chunk's of level 0 (a grid
    /// start).
    pub(crate) fn read(b: &[u8; ENTRY_LEN]) -> Result<Self, IndexError> {
        let flags = b.get(ENTRY_FLAGS_AT).copied().unwrap_or(0);
        if flags & !ENTRY_FLAGS_KNOWN != 0 {
            return Err(IndexError::Invalid("an entry flag this build doesn't know"));
        }
        let e = Self::decode(b);
        let marked = flags & ENTRY_BREAK == 0 || e.relation_break || e.grid_start;
        if marked && e.is_valid() {
            Ok(e)
        } else {
            Err(IndexError::BadEntries)
        }
    }

    /// Read an entry from its first [ENTRY_LEN] bytes, unchecked: [IndexBlock::read] and [IndexBlock::track_entries] check
    /// each entry they hand out.
    pub fn decode(b: &[u8; ENTRY_LEN]) -> Self {
        #[rustfmt::skip]
        let [
            o0, o1, o2, o3, o4, o5, o6, o7, l0, l1, l2, l3, kind, level, tree, flags,
            t0, t1, t2, t3, t4, t5, t6, t7, n0, n1, n2, n3, r0, r1, r2, r3,
            i0, i1, i2, i3, i4, i5, i6, i7, c0, c1, c2, c3, c4, c5, c6, c7,
            f0, f1, f2, f3, f4, f5, f6, f7, s0, s1, s2, s3, s4, s5, s6, s7,
            e0, e1, e2, e3, e4, e5, e6, e7,
            a0, a1, a2, a3, a4, a5, a6, a7, z0, z1, z2, z3, z4, z5, z6, z7,
            u @ ..
        ] = *b;
        Self {
            offset: u64::from_le_bytes([o0, o1, o2, o3, o4, o5, o6, o7]),
            len: u32::from_le_bytes([l0, l1, l2, l3]),
            kind: BlockKind::from_u8(kind),
            level,
            tree,
            track_id: TrackId::new(u64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7])),
            number: u32::from_le_bytes([n0, n1, n2, n3]),
            second: u32::from_le_bytes([r0, r1, r2, r3]),
            first_item: ItemNum::new(u64::from_le_bytes([i0, i1, i2, i3, i4, i5, i6, i7])),
            count: u64::from_le_bytes([c0, c1, c2, c3, c4, c5, c6, c7]),
            first_tick: i64::from_le_bytes([f0, f1, f2, f3, f4, f5, f6, f7]),
            last_tick: i64::from_le_bytes([s0, s1, s2, s3, s4, s5, s6, s7]),
            latest_end: i64::from_le_bytes([e0, e1, e2, e3, e4, e5, e6, e7]),
            repeat: flags & ENTRY_REPEAT != 0,
            relation_break: flags & ENTRY_BREAK != 0
                && BlockKind::from_u8(kind) == BlockKind::Events,
            grid_start: flags & ENTRY_BREAK != 0
                && BlockKind::from_u8(kind) == BlockKind::Series
                && level == 0,
            unhashed: flags & ENTRY_UNHASHED != 0,
            unit: UnitHash(u),
            range: (flags & ENTRY_RANGE != 0).then(|| {
                (
                    u64::from_le_bytes([a0, a1, a2, a3, a4, a5, a6, a7]),
                    u64::from_le_bytes([z0, z1, z2, z3, z4, z5, z6, z7]),
                )
            }),
            tile: (flags & ENTRY_TILE != 0).then(|| {
                u128::from_le_bytes([
                    a0, a1, a2, a3, a4, a5, a6, a7, z0, z1, z2, z3, z4, z5, z6, z7,
                ])
            }),
            key: (flags & ENTRY_KEYED != 0).then_some(KeyId {
                head: [a0, a1, a2, a3, a4, a5, a6, a7],
                len: u32::from_le_bytes([r0, r1, r2, r3]),
                hash: u64::from_le_bytes([z0, z1, z2, z3, z4, z5, z6, z7]),
            }),
            deleted: flags & ENTRY_DELETED != 0,
        }
    }

    /// Whether the entry names a block ([Self::is_in_range]), its range, if any, is a chunk's and doesn't
    /// decrease, and a tile number is a series chunk's or a series summary block's, never beside a range.
    fn is_valid(&self) -> bool {
        let range = match self.range {
            None => true,
            Some((lo, hi)) => {
                lo <= hi && matches!(self.kind, BlockKind::Events | BlockKind::Series)
            }
        };
        let tile = self.tile.is_none()
            || (self.range.is_none()
                && (self.kind == BlockKind::Series
                    || (self.kind == BlockKind::TileSummary
                        && crate::summary::Tree::from_u8(self.tree)
                            .is_some_and(crate::summary::Tree::is_series))));
        let mark = (!self.relation_break || self.kind == BlockKind::Events)
            && (!self.grid_start || (self.kind == BlockKind::Series && self.level == 0));
        let unit = !self.unhashed || self.unit.is_none();
        // an overview is a grid chunk's; a scan's entry of one carries no tile number, the reader reads its head
        let level = match self.kind {
            BlockKind::Events => self.level == 0,
            BlockKind::Series => self.level <= GRID_OVERVIEW_LEVELS_MAX,
            _ => true,
        };
        range && tile && mark && unit && level && self.is_keyed_valid() && self.is_in_range()
    }

    /// Whether a key and a deletion are where they may be: a key on a state record's entry of a block of keyed puts
    /// and on no other, marked repeated, of level 0 without a range or a tile, its head zero past its length and the
    /// length within the cap; a deletion only with a key.
    fn is_keyed_valid(&self) -> bool {
        let Some(key) = self.key else {
            return !self.deleted && self.kind != BlockKind::KeyedPuts;
        };
        self.track_id == STATE_TRACK_ID
            && self.kind == BlockKind::KeyedPuts
            && self.repeat
            && self.level == 0
            && self.range.is_none()
            && self.tile.is_none()
            && key.len == self.second
            && key.is_valid()
    }

    /// Whether the entry names a block a reader may fetch: its length that of a block, its end within a u64.
    fn is_in_range(&self) -> bool {
        let len = usize::try_from(self.len).ok();
        len.is_some_and(|l| (BLOCK_LEN_MIN..=MAX_BLOCK_LEN).contains(&l))
            && self.offset.checked_add(u64::from(self.len)).is_some()
    }
}

/// A checkpoint or a final index.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum IndexKind {
    /// The blocks since the previous checkpoint, in file order.
    Checkpoint,
    /// Blocks sorted by track id, then offset, with a directory of tracks.
    Final,
}

impl IndexKind {
    /// The head's kind byte (56).
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Checkpoint => 0,
            Self::Final => 1,
        }
    }

    /// The kind of kind byte `v`: [IndexError::UnknownKind] for a kind this build doesn't know.
    pub fn from_u8(v: u8) -> Result<Self, IndexError> {
        match v {
            0 => Ok(Self::Checkpoint),
            1 => Ok(Self::Final),
            k => Err(IndexError::UnknownKind(k)),
        }
    }
}

/// The fixed part of an index head.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IndexHead {
    pub kind: IndexKind,
    /// Where this block starts in the piece.
    pub self_offset: u64,
    /// The previous index block of the same kind in the piece.
    pub prev: Option<u64>,
    /// Entries per page of a final index, 1 to [INDEX_PAGE_ENTRIES_MAX] ([IndexPolicy::page_entries]); a checkpoint
    /// has no pages and writes 0 whatever this says.
    pub page_entries: u32,
}

impl IndexHead {
    /// Entries per page as written: 0 in a checkpoint.
    fn pages_of(&self) -> u32 {
        match self.kind {
            IndexKind::Checkpoint => 0,
            IndexKind::Final => self.page_entries,
        }
    }
}

/// One track of a final index's directory.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TrackList {
    pub track_id: TrackId,
    /// Index of its first entry in the block.
    pub first: u32,
    pub count: u32,
    /// CRC-32C of its entries' bytes.
    pub crc: u32,
    /// Index of its first page among the block's page rows.
    pub first_page: u32,
    /// CRC-32C of its page rows' bytes.
    pub rows_crc: u32,
    /// The list states the stretches of its series chunks of level 0 ([StretchRow]): all of them, none for a track
    /// of no such chunk. False where its writer didn't know them all.
    pub stretches_known: bool,
    /// Index of its first stretch among the block's stretch rows.
    pub first_stretch: u32,
    /// Its stretch rows: none where [Self::stretches_known] is false.
    pub stretches: u32,
    /// CRC-32C of its stretch rows' bytes.
    pub stretches_crc: u32,
}

impl TrackList {
    fn decode(b: &[u8; TRACK_LEN]) -> Self {
        let (words, _) = b.as_chunks::<4>();
        let word = |i: usize| words.get(i).copied().map_or(0, u32::from_le_bytes);
        let id = b.first_chunk::<8>().copied().map_or(0, u64::from_le_bytes);
        Self {
            track_id: TrackId::new(id),
            first: word(2),
            count: word(3),
            crc: word(4),
            first_page: word(5),
            rows_crc: word(6),
            stretches_known: word(7) & TRACK_STRETCHES != 0,
            first_stretch: word(8),
            stretches: word(9),
            stretches_crc: word(10),
        }
    }

    fn encode(&self) -> [u8; TRACK_LEN] {
        let mut out = [0u8; TRACK_LEN];
        let flags = if self.stretches_known {
            TRACK_STRETCHES
        } else {
            0
        };
        let fields = self
            .track_id
            .get()
            .to_le_bytes()
            .into_iter()
            .chain(self.first.to_le_bytes())
            .chain(self.count.to_le_bytes())
            .chain(self.crc.to_le_bytes())
            .chain(self.first_page.to_le_bytes())
            .chain(self.rows_crc.to_le_bytes())
            .chain(flags.to_le_bytes())
            .chain(self.first_stretch.to_le_bytes())
            .chain(self.stretches.to_le_bytes())
            .chain(self.stretches_crc.to_le_bytes());
        for (d, s) in out.iter_mut().zip(fields) {
            *d = s;
        }
        out
    }
}

/// One page of a track's list in a final index: the CRC of its entries and what they cover, so a reader finds the
/// pages that hold a stretch of items or ticks without reading their entries.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PageRow {
    /// CRC-32C of the page's entries' bytes.
    pub crc: u32,
    /// The smallest first item of its entries.
    pub first_item: ItemNum,
    /// The largest end item of its entries ([IndexEntry::end_item]).
    pub end_item: ItemNum,
    /// The smallest first tick of its entries.
    pub first_tick: i64,
    /// The largest last tick of its entries.
    pub last_tick: i64,
    /// The largest latest end of its entries: an events chunk's spans reach that far.
    pub latest_end: i64,
    /// The smallest low and the largest high of its entries' ranges ([IndexEntry::range]); None when none has one.
    pub range: Option<(u64, u64)>,
}

/// Bit 0 of a page row's flags: it holds a range.
const PAGE_RANGE: u32 = 1;

impl PageRow {
    /// The row of the entries in `bytes`, `entry_len` bytes each (at least [ENTRY_LEN], else none is read): their
    /// CRC, and their smallest and largest items, ticks and range values, each entry read alike whatever its kind.
    /// No entry gives the bounds a range can't have: first item [ItemNum::MAX], end item 0.
    pub fn of_entries(bytes: &[u8], entry_len: usize) -> Self {
        let mut row = Self {
            crc: CRC.checksum(bytes),
            first_item: ItemNum::MAX,
            end_item: ItemNum::ZERO,
            first_tick: i64::MAX,
            last_tick: i64::MIN,
            latest_end: i64::MIN,
            range: None,
        };
        if entry_len < ENTRY_LEN {
            return row;
        }
        let entries = bytes
            .chunks_exact(entry_len)
            .filter_map(|e| e.first_chunk::<ENTRY_LEN>())
            .map(IndexEntry::decode);
        for e in entries {
            row.first_item = row.first_item.min(e.first_item);
            row.end_item = row.end_item.max(e.end_item());
            row.first_tick = row.first_tick.min(e.first_tick);
            row.last_tick = row.last_tick.max(e.last_tick);
            row.latest_end = row.latest_end.max(e.latest_end);
            if let Some((lo, hi)) = e.range {
                row.range = Some(row.range.map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
            }
        }
        row
    }

    /// Whether an entry of the page may hold an item of `first..end`.
    pub fn holds_items(&self, first: ItemNum, end: ItemNum) -> bool {
        self.first_item < end && first < self.end_item
    }

    /// Whether an entry of the page may reach a tick of `first..=last`: its first tick at most `last`, and its last
    /// tick or latest end at least `first`.
    pub fn reaches_ticks(&self, first: i64, last: i64) -> bool {
        self.first_tick <= last && self.last_tick.max(self.latest_end) >= first
    }

    /// The row of `entries` as a final index writes them: pages of entries a reader holds read like a final index's.
    #[cfg(feature = "alloc")]
    pub(crate) fn of_held(entries: &[IndexEntry]) -> Self {
        let mut bytes = alloc::vec::Vec::with_capacity(entries.len().saturating_mul(ENTRY_LEN));
        for e in entries {
            bytes.extend_from_slice(&e.encode());
        }
        Self::of_entries(&bytes, ENTRY_LEN)
    }

    fn decode(b: &[u8; PAGE_LEN]) -> Self {
        #[rustfmt::skip]
        let [
            c0, c1, c2, c3, f0, f1, f2, f3,
            i0, i1, i2, i3, i4, i5, i6, i7,
            e0, e1, e2, e3, e4, e5, e6, e7,
            t0, t1, t2, t3, t4, t5, t6, t7,
            s0, s1, s2, s3, s4, s5, s6, s7,
            l0, l1, l2, l3, l4, l5, l6, l7,
            a0, a1, a2, a3, a4, a5, a6, a7,
            z0, z1, z2, z3, z4, z5, z6, z7,
        ] = *b;
        let range = u32::from_le_bytes([f0, f1, f2, f3]) & PAGE_RANGE != 0;
        Self {
            crc: u32::from_le_bytes([c0, c1, c2, c3]),
            first_item: ItemNum::new(u64::from_le_bytes([i0, i1, i2, i3, i4, i5, i6, i7])),
            end_item: ItemNum::new(u64::from_le_bytes([e0, e1, e2, e3, e4, e5, e6, e7])),
            first_tick: i64::from_le_bytes([t0, t1, t2, t3, t4, t5, t6, t7]),
            last_tick: i64::from_le_bytes([s0, s1, s2, s3, s4, s5, s6, s7]),
            latest_end: i64::from_le_bytes([l0, l1, l2, l3, l4, l5, l6, l7]),
            range: range.then(|| {
                (
                    u64::from_le_bytes([a0, a1, a2, a3, a4, a5, a6, a7]),
                    u64::from_le_bytes([z0, z1, z2, z3, z4, z5, z6, z7]),
                )
            }),
        }
    }

    /// The row's bytes as a final index holds them.
    pub fn encode(&self) -> [u8; PAGE_LEN] {
        let mut out = [0u8; PAGE_LEN];
        let (lo, hi) = self.range.unwrap_or_default();
        let flags = if self.range.is_some() { PAGE_RANGE } else { 0 };
        let fields = self
            .crc
            .to_le_bytes()
            .into_iter()
            .chain(flags.to_le_bytes())
            .chain(self.first_item.get().to_le_bytes())
            .chain(self.end_item.get().to_le_bytes())
            .chain(self.first_tick.to_le_bytes())
            .chain(self.last_tick.to_le_bytes())
            .chain(self.latest_end.to_le_bytes())
            .chain(lo.to_le_bytes())
            .chain(hi.to_le_bytes());
        for (d, s) in out.iter_mut().zip(fields) {
            *d = s;
        }
        out
    }
}

/// Pages of a list of `count` entries, `page_entries` a page: none for 0 a page.
fn pages_of(count: usize, page_entries: usize) -> usize {
    match page_entries {
        0 => 0,
        p => count.div_ceil(p),
    }
}

/// The kind byte (56) of index block `block` when it names a kind this build doesn't know.
#[cfg(feature = "alloc")]
pub(crate) fn unknown_kind(block: &Block<'_>) -> Option<u8> {
    let k = *block.covered.get(KIND_AT)?;
    let unknown =
        block.kind == BlockKind::Index && block.body_known() && IndexKind::from_u8(k).is_err();
    unknown.then_some(k)
}

/// Why an index, close, tail or piece head block can't be read or written.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IndexError {
    Block(BlockError),
    /// The block is of another kind or version.
    Kind,
    /// The head CRC doesn't match.
    BadHeadCrc,
    /// The head or the body is out of range.
    BadHead,
    /// A track's entries don't match their CRC or its list, or an entry names no block (a length outside a block's).
    BadEntries,
    /// An index head's kind byte (56) names a kind this build doesn't know: a later writer's. The block is a block
    /// like any; only its entries don't read.
    UnknownKind(u8),
    /// A piece head's integrity byte (146) is no [Integrity](crate::piece::Integrity) level.
    UnknownIntegrity {
        level: u8,
    },
    /// The buffer is shorter than the block.
    Full {
        needed: usize,
    },
    /// The entries break a rule of the format (a final index not sorted by track, too many entries).
    Invalid(&'static str),
    /// A count, length or offset of the head is over its bound.
    Bound(BoundError),
    /// A write would list more than `max` state entries in the piece, which lists `used`
    /// ([IndexPolicy::state_entries_max]): the piece is full of state records, a new piece takes them.
    StateEntries {
        max: usize,
        used: usize,
    },
}

impl From<BlockError> for IndexError {
    fn from(e: BlockError) -> Self {
        Self::Block(e)
    }
}

impl core::fmt::Display for IndexError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Block(e) => write!(f, "{e}"),
            Self::Kind => write!(f, "a block of another kind or version"),
            Self::BadHeadCrc => write!(f, "the head CRC doesn't match"),
            Self::BadHead => write!(f, "the head or the body is out of range"),
            Self::BadEntries => write!(f, "a track's entries don't match their CRC or list"),
            Self::UnknownKind(k) => write!(f, "an index of kind {k}, unknown to this reader"),
            Self::UnknownIntegrity { level } => {
                write!(f, "integrity byte {level} is no integrity level")
            }
            Self::Full { needed } => write!(f, "the buffer is short: {needed} bytes needed"),
            Self::Invalid(what) => write!(f, "{what}"),
            Self::Bound(e) => write!(f, "{e}"),
            Self::StateEntries { max, used } => write!(
                f,
                "more than {max} state entries in the piece ({used} listed): a new piece takes them"
            ),
        }
    }
}

impl core::error::Error for IndexError {}

impl From<BoundError> for IndexError {
    fn from(e: BoundError) -> Self {
        Self::Bound(e)
    }
}

/// Whether `entries`, by offset, name blocks one after the other that don't overlap: each block once, but a block
/// of state records once per record (state entries of one offset and length).
///
/// A reader that merges the entries of several pages
/// ([IndexPage::read_entries](crate::reader::IndexPage::read_entries)) sorts them by offset and checks them with
/// this, as [TapeReader::entries](crate::TapeReader::entries) checks a piece's.
pub fn in_file_order<'a>(entries: impl IntoIterator<Item = &'a IndexEntry>) -> bool {
    let mut prev: Option<&IndexEntry> = None;
    for e in entries {
        let fits = prev.is_none_or(|p| {
            if p.offset == e.offset {
                p.track_id == STATE_TRACK_ID && e.track_id == STATE_TRACK_ID && p.len == e.len
            } else {
                p.offset.saturating_add(u64::from(p.len)) <= e.offset
            }
        });
        if !fits {
            return false;
        }
        prev = Some(e);
    }
    true
}

/// Tracks a final index over `entries` (sorted by track id) has.
pub fn track_count(entries: &[IndexEntry]) -> usize {
    entries.chunk_by(|a, b| a.track_id == b.track_id).count()
}

/// Bytes of a checkpoint index block with `entries`; saturating at `usize::MAX`, a length over [MAX_BLOCK_LEN] no
/// writer takes.
#[cfg(feature = "alloc")]
pub(crate) const fn checkpoint_len(entries: usize) -> usize {
    RowLens::WRITTEN.checkpoint_len(entries)
}

/// Bytes of a final index block with `entries`, `tracks` directory tracks, `pages` page rows and `stretches` stretch
/// rows; saturating at `usize::MAX`, a length over [MAX_BLOCK_LEN] no writer takes.
#[cfg(feature = "alloc")]
pub(crate) const fn block_len(
    entries: usize,
    tracks: usize,
    pages: usize,
    stretches: usize,
) -> usize {
    RowLens::WRITTEN.final_len(entries, tracks, pages, stretches)
}

/// Pages of the final index over `entries` (sorted by track id), `page_entries` entries a page; saturating.
pub(crate) fn page_count(entries: &[IndexEntry], page_entries: u32) -> usize {
    entries
        .chunk_by(|a, b| a.track_id == b.track_id)
        .map(|t| pages_of(t.len(), u32_len(page_entries)))
        .fold(0, usize::saturating_add)
}

/// Bytes of the index block [write_index] writes for `head`, `entries` and `stretches`; saturating at `usize::MAX`, a
/// length over [MAX_BLOCK_LEN] no writer takes.
pub fn index_len(
    head: &IndexHead,
    entries: &[IndexEntry],
    stretches: &[TrackStretches<'_>],
) -> usize {
    index_len_as(head, entries, stretches, &RowLens::WRITTEN)
}

/// [index_len] of an index whose rows are `lens` long.
pub fn index_len_as(
    head: &IndexHead,
    entries: &[IndexEntry],
    stretches: &[TrackStretches<'_>],
    lens: &RowLens,
) -> usize {
    match head.kind {
        IndexKind::Checkpoint => lens.checkpoint_len(entries.len()),
        IndexKind::Final => lens.final_len(
            entries.len(),
            track_count(entries),
            page_count(entries, head.page_entries),
            stretch_count(stretches),
        ),
    }
}

/// Write the CRC of the block `buf` (exactly its bytes).
///
/// # Panics
///
/// When `buf` is shorter than a block header and its CRC.
pub(crate) fn seal(buf: &mut [u8]) {
    assert!(
        buf.len() >= BLOCK_LEN_MIN,
        "a block of {} bytes is shorter than a header and a CRC",
        buf.len()
    );
    if let Some((body, crc)) = buf.split_last_chunk_mut::<CRC_LEN>() {
        *crc = CRC.checksum(body).to_le_bytes();
    }
}

/// Rewrite the head CRC of the good index block `block` after its header changed (its seq). A block whose head is
/// out of range ([IndexBlock::head_len]) keeps its head CRC: its head reads as bad before and after.
pub(crate) fn restamp_head(block: &mut [u8]) {
    if let Ok(at) = IndexBlock::head_len(block)
        && let Some(crc) = head_crc(block, at)
        && let Some((_, rest)) = block.split_first_chunk_mut::<PRE_CRC_LEN>()
        && let Some((slot, _)) = rest.split_first_chunk_mut::<4>()
    {
        *slot = crc.to_le_bytes();
    }
}

/// CRC-32C over bytes 0..28 and 32..`head_end`, the directory's end; None when the block is shorter.
fn head_crc(b: &[u8], head_end: usize) -> Option<u32> {
    let mut d = CRC.digest();
    d.update(b.get(..PRE_CRC_LEN)?);
    d.update(b.get(PRE_CRC_LEN + 4..head_end)?);
    Some(d.finalize())
}

/// Write an index block listing `entries` into `buf`, a final index stating `stretches`; returns its length
/// ([index_len]).
///
/// A final index's entries must be sorted by track id, then offset, the state records of one block in block order,
/// and its head's entries per page within 1 to [INDEX_PAGE_ENTRIES_MAX]. Its stretches go by ascending track id, each
/// track's as [StretchRow::merge] joins its chunks: a track of series chunks of level 0 not among them states none
/// ([TrackList::stretches_known]). A checkpoint states no stretches.
pub fn write_index(
    buf: &mut [u8],
    id: BlockId,
    head: &IndexHead,
    entries: &[IndexEntry],
    stretches: &[TrackStretches<'_>],
) -> Result<usize, IndexError> {
    write_index_as(buf, id, head, entries, stretches, &RowLens::WRITTEN)
}

/// [write_index] with rows `lens` long: a later writer's index, to test a reader with.
///
/// Refuses lengths shorter than [RowLens::WRITTEN] ([IndexError::Invalid]).
pub fn write_index_as(
    buf: &mut [u8],
    id: BlockId,
    head: &IndexHead,
    entries: &[IndexEntry],
    stretches: &[TrackStretches<'_>],
    lens: &RowLens,
) -> Result<usize, IndexError> {
    if lens.dir_at < DIR_AT
        || lens.entry < ENTRY_LEN
        || lens.track < TRACK_LEN
        || lens.page < PAGE_LEN
        || lens.stretch < STRETCH_LEN
    {
        return Err(IndexError::Invalid("rows shorter than this build writes"));
    }
    let tracks = match head.kind {
        IndexKind::Checkpoint => 0,
        IndexKind::Final => {
            if entries
                .windows(2)
                .any(|w| matches!(w, [a, b] if !a.precedes(b)))
            {
                return Err(IndexError::Invalid(
                    "final index not sorted by track and offset",
                ));
            }
            // a reader refuses a track whose blocks overlap (IndexBlock::track_entries), so no writer writes one
            if entries
                .chunk_by(|a, b| a.track_id == b.track_id)
                .any(|t| !in_file_order(t))
            {
                return Err(IndexError::Invalid("a track's blocks overlap"));
            }
            if !(1..=INDEX_PAGE_ENTRIES_MAX).contains(&head.page_entries) {
                return Err(IndexError::Invalid(
                    "entries per page outside 1 to INDEX_PAGE_ENTRIES_MAX",
                ));
            }
            if !stretches_fit(entries, stretches) {
                return Err(IndexError::Invalid(
                    "stretches out of order, of no track listed, or not holding its chunks",
                ));
            }
            track_count(entries)
        }
    };
    if entries.iter().any(|e| !e.is_in_range()) {
        return Err(IndexError::Invalid("an entry names no block"));
    }
    if entries.iter().any(|e| !e.is_valid()) {
        return Err(IndexError::Invalid(
            "a range that decreases or isn't a chunk's",
        ));
    }
    let page_entries = head.pages_of();
    let (pages, stretched) = match head.kind {
        IndexKind::Checkpoint => (0, 0),
        IndexKind::Final => (page_count(entries, page_entries), stretch_count(stretches)),
    };
    let len = index_len_as(head, entries, stretches, lens);
    let too_long = IndexError::Invalid("index longer than a block");
    if len > MAX_BLOCK_LEN {
        return Err(too_long);
    }
    let count = u32::try_from(entries.len()).ok().ok_or(too_long)?;
    let short = IndexError::Full { needed: len };
    let buf = buf.get_mut(..len).ok_or(short)?;
    // the parts below sum to len, at most MAX_BLOCK_LEN
    let dir_len = tracks.checked_mul(lens.track).ok_or(too_long)?;
    let pages_len = pages.checked_mul(lens.page).ok_or(too_long)?;
    let stretches_len = stretched.checked_mul(lens.stretch).ok_or(too_long)?;
    let entries_at = lens
        .dir_at
        .checked_add(dir_len)
        .and_then(|n| n.checked_add(pages_len))
        .and_then(|n| n.checked_add(stretches_len))
        .ok_or(too_long)?;
    let (header, rest) = buf.split_first_chunk_mut::<HEADER_LEN>().ok_or(short)?;
    let fixed_len = lens.dir_at.checked_sub(HEADER_LEN).ok_or(too_long)?;
    let (fixed, rest) = rest.split_at_mut_checked(fixed_len).ok_or(short)?;
    let (dir, rest) = rest.split_at_mut_checked(dir_len).ok_or(short)?;
    let (page_bytes, rest) = rest.split_at_mut_checked(pages_len).ok_or(short)?;
    let (stretch_bytes, rest) = rest.split_at_mut_checked(stretches_len).ok_or(short)?;
    let (entry_bytes, _) = rest.split_last_chunk_mut::<CRC_LEN>().ok_or(short)?;

    put_header(header, BlockKind::Index, len, count, id).ok_or(too_long)?;
    // the kind, then flags, none yet
    let kind_flags = [head.kind.to_u8(), 0];
    // each row as long as this build writes it, under u16::MAX
    let row_len = |n: usize| u16::try_from(n).ok().ok_or(too_long);
    let fields = u32::try_from(entries_at)
        .ok()
        .ok_or(too_long)?
        .to_le_bytes()
        .into_iter()
        .chain(u32::try_from(tracks).ok().ok_or(too_long)?.to_le_bytes())
        .chain(head.self_offset.to_le_bytes())
        .chain(head.prev.unwrap_or(NONE).to_le_bytes())
        .chain(kind_flags)
        .chain(row_len(lens.entry)?.to_le_bytes())
        .chain(page_entries.to_le_bytes())
        .chain(row_len(lens.dir_at)?.to_le_bytes())
        .chain(row_len(lens.track)?.to_le_bytes())
        .chain(row_len(lens.page)?.to_le_bytes())
        .chain(row_len(lens.stretch)?.to_le_bytes());
    let mut fields = fields.chain(core::iter::repeat(lens.fill));
    for d in fixed.iter_mut() {
        *d = fields.next().unwrap_or(lens.fill);
    }
    for (slot, e) in entry_bytes.chunks_exact_mut(lens.entry).zip(entries) {
        put_row(slot, &e.encode(), lens.fill);
    }
    let mut page_slots = page_bytes.chunks_exact_mut(lens.page);
    let mut stretch_slots = stretch_bytes.chunks_exact_mut(lens.stretch);
    // a checkpoint has no track: its entries per page, 0, cut no page
    let page_len = u32_len(page_entries)
        .checked_mul(lens.entry)
        .ok_or(too_long)?
        .max(lens.entry);
    let mut rest: &[u8] = entry_bytes;
    let mut first = 0u32;
    let mut first_page = 0u32;
    let mut first_stretch = 0u32;
    for (slot, track) in dir
        .chunks_exact_mut(lens.track)
        .zip(entries.chunk_by(|a, b| a.track_id == b.track_id))
    {
        let n = track.len().checked_mul(lens.entry).ok_or(too_long)?;
        let (bytes, r) = rest.split_at_checked(n).ok_or(short)?;
        rest = r;
        let count = u32::try_from(track.len()).ok().ok_or(too_long)?;
        let mut rows = CRC.digest();
        let mut pages = 0u32;
        for page in bytes.chunks(page_len) {
            let slot = page_slots.next().ok_or(short)?;
            put_row(
                slot,
                &PageRow::of_entries(page, lens.entry).encode(),
                lens.fill,
            );
            rows.update(slot);
            pages = pages.checked_add(1).ok_or(too_long)?;
        }
        let track_id = track.first().map_or(RECORDS_TRACK_ID, |e| e.track_id);
        let given = stretches
            .binary_search_by_key(&track_id, |t| t.track_id)
            .ok()
            .and_then(|i| stretches.get(i));
        let mut stretched = CRC.digest();
        let mut n = 0u32;
        for r in given.map_or(&[][..], |t| t.rows) {
            // stretches_fit took each row's scale
            let row = r
                .encode()
                .ok_or(IndexError::Invalid("a scale a stretch row doesn't hold"))?;
            let slot = stretch_slots.next().ok_or(short)?;
            put_row(slot, &row, lens.fill);
            stretched.update(slot);
            n = n.checked_add(1).ok_or(too_long)?;
        }
        let list = TrackList {
            track_id,
            first,
            count,
            crc: CRC.checksum(bytes),
            first_page,
            rows_crc: rows.finalize(),
            stretches_known: given.is_some() || !track.iter().any(is_stretched),
            first_stretch,
            stretches: n,
            stretches_crc: stretched.finalize(),
        };
        put_row(slot, &list.encode(), lens.fill);
        first = first.checked_add(count).ok_or(too_long)?;
        first_page = first_page.checked_add(pages).ok_or(too_long)?;
        first_stretch = first_stretch.checked_add(n).ok_or(too_long)?;
    }
    let head_end = lens.dir_at.checked_add(dir_len).ok_or(too_long)?;
    let hc = head_crc(buf, head_end).ok_or(short)?;
    let (_, rest) = buf.split_first_chunk_mut::<PRE_CRC_LEN>().ok_or(short)?;
    let (slot, _) = rest.split_first_chunk_mut::<4>().ok_or(short)?;
    *slot = hc.to_le_bytes();
    seal(buf);
    Ok(len)
}

/// An index block read in place: from a whole block ([Self::read]), or from its head alone ([Self::read_head]) for
/// a reader that fetches only the entries of one track.
#[derive(Copy, Clone, Debug)]
pub struct IndexBlock<'b> {
    /// The block's bytes, or its head's alone
    bytes: &'b [u8],
    len: usize,
    entries_at: usize,
    entry_len: usize,
    entries: usize,
    /// The directory, ascending track id, the lists back to back over the entries
    dir: Rows<'b, TRACK_LEN>,
    /// The page rows, each list's back to back in directory order; none when only the head was read
    pages: Rows<'b, PAGE_LEN>,
    /// Where the page rows start: the directory's end
    rows_at: usize,
    /// Page rows the head states, read or not
    page_rows: usize,
    /// The stretch rows, each list's back to back in directory order; none when only the head was read
    stretches: Rows<'b, STRETCH_LEN>,
    /// Where the stretch rows start: the page rows' end
    stretches_at: usize,
    /// Stretch rows the head states, read or not
    stretch_rows: usize,
    /// Entries per page, 0 in a checkpoint
    page_entries: usize,
    kind: IndexKind,
    self_offset: u64,
    prev: u64,
}

impl<'b> IndexBlock<'b> {
    /// The index of a good block (CRC checked); every entry names a block, and a final index's entries are in the
    /// order [write_index] writes them: by track, then offset, each track's blocks in file order
    /// ([IndexError::BadEntries] else).
    pub fn read(block: &Block<'b>) -> Result<Self, IndexError> {
        if block.kind != BlockKind::Index || !block.body_known() {
            return Err(IndexError::Kind);
        }
        let ix = Self::read_head(block.bytes())?;
        let mut n = 0usize;
        let mut prev: Option<IndexEntry> = None;
        for i in 0..ix.entries {
            let Some(b) = ix.entry_bytes(i) else { break };
            let e = IndexEntry::read(b)?;
            if ix.kind == IndexKind::Final
                && let Some(p) = &prev
                && !(p.precedes(&e) && (p.track_id != e.track_id || in_file_order([p, &e])))
            {
                return Err(IndexError::BadEntries);
            }
            prev = Some(e);
            n = n.saturating_add(1);
        }
        if n != ix.entries {
            return Err(IndexError::BadHead);
        }
        for list in ix.tracks() {
            let (from, len) = ix.track_range(&list);
            let bytes = block
                .bytes()
                .get(from..from.saturating_add(len))
                .ok_or(IndexError::BadEntries)?;
            ix.check_pages(&list, bytes)?;
            ix.check_stretches(&list)?;
        }
        Ok(ix)
    }

    /// Bytes of the head of the index block whose first [HEAD_LEN_PREFIX] bytes are `header`, up to the directory's
    /// end: what [Self::read_head] needs.
    pub fn head_len(header: &[u8]) -> Result<usize, IndexError> {
        let len = crate::block_len(header)?;
        if header.len() < HEAD_LEN_PREFIX {
            return Err(IndexError::Block(BlockError::Short {
                needed: HEAD_LEN_PREFIX,
            }));
        }
        if header.get(4) != Some(&VERSION)
            || header.get(5).map(|k| BlockKind::from_u8(*k)) != Some(BlockKind::Index)
        {
            return Err(IndexError::Kind);
        }
        let max = len.checked_sub(CRC_LEN).ok_or(IndexError::BadHeadCrc)?;
        // a later kind may lay out its head another way: it is refused before its other fields
        IndexKind::from_u8(le_u8(header, KIND_AT).ok_or(IndexError::BadHeadCrc)?)?;
        let (Some(at), Some(tracks), Some(dir_at), Some(track_len)) = (
            file_u32(header, 32),
            file_u32(header, 36),
            file_u16(header, DIR_AT_AT),
            file_u16(header, TRACK_LEN_AT),
        ) else {
            return Err(IndexError::BadHeadCrc);
        };
        // read before the head CRC can be checked: out of range, the head can't be trusted
        let (Ok(at), Ok(tracks), Ok(dir_at), Ok(track_len)) = (
            at.within(max),
            tracks.within(max),
            dir_at.within(max),
            track_len.within(max),
        ) else {
            return Err(IndexError::BadHeadCrc);
        };
        // a fixed part shorter than this build's
        if dir_at < HEAD_LEN_PREFIX {
            return Err(IndexError::BadHead);
        }
        // a track length below TRACK_LEN still says where the head ends: read_head refuses it, its CRC checked
        tracks
            .checked_mul(track_len)
            .and_then(|d| d.checked_add(dir_at))
            .filter(|end| *end <= at)
            .ok_or(IndexError::BadHeadCrc)
    }

    /// Read the head of an index block from `bytes`, its first [Self::head_len] bytes or more, head CRC checked: the
    /// directory. Bytes that reach the entries hold the page rows too, each list's checked by its CRC
    /// ([IndexError::BadEntries] else). Entries are only read from a whole block, through [Self::track_entries] or
    /// through [Self::page_entries].
    pub fn read_head(bytes: &'b [u8]) -> Result<Self, IndexError> {
        if bytes.len() < HEADER_LEN {
            return Err(IndexError::Block(BlockError::Short { needed: HEADER_LEN }));
        }
        let dir_end = Self::head_len(bytes)?;
        if bytes.len() < dir_end {
            return Err(IndexError::Block(BlockError::Short { needed: dir_end }));
        }
        if head_crc(bytes, dir_end) != le_u32(bytes, 28) {
            return Err(IndexError::BadHeadCrc);
        }
        let len = crate::block_len(bytes)?;
        let bad = IndexError::BadHead;
        // head_len took it within the block, at or past the directory's end
        let entries_at = file_u32(bytes, 32).ok_or(bad)?.within(len)?;
        let kind = IndexKind::from_u8(le_u8(bytes, KIND_AT).ok_or(bad)?)?;
        // an index of no entries is shorter than one entry: bounded by the format, not the block
        let entry_len = file_u16(bytes, 58).ok_or(bad)?.at_most(INDEX_LEN_MAX)?;
        let row_len = |at: usize| -> Result<usize, IndexError> {
            Ok(file_u16(bytes, at).ok_or(bad)?.at_most(INDEX_LEN_MAX)?)
        };
        let (dir_at, track_len) = (row_len(DIR_AT_AT)?, row_len(TRACK_LEN_AT)?);
        let (page_len, stretch_len) = (row_len(PAGE_LEN_AT)?, row_len(STRETCH_LEN_AT)?);
        // each row at least as long as this build reads it; longer rows hold a later writer's fields after
        if entry_len < ENTRY_LEN
            || track_len < TRACK_LEN
            || page_len < PAGE_LEN
            || stretch_len < STRETCH_LEN
        {
            return Err(bad);
        }
        let tracks = file_u32(bytes, 36).ok_or(bad)?.within(len)?;
        let entries = file_u32(bytes, 12).ok_or(bad)?.within(len)?;
        let paged = kind == IndexKind::Final;
        let page_entries = if paged {
            file_u32(bytes, 60)
                .ok_or(bad)?
                .at_most(u32_len(INDEX_PAGE_ENTRIES_MAX))?
        } else {
            0
        };
        // a final index is paged, of pages of at least an entry
        if paged && page_entries == 0 {
            return Err(bad);
        }
        let body = entries
            .checked_mul(entry_len)
            .and_then(|b| b.checked_add(entries_at))
            .and_then(|b| b.checked_add(CRC_LEN));
        // the page rows, then the stretch rows, fill the block from the directory's end to the entries
        let rows_len = entries_at.checked_sub(dir_end).ok_or(bad)?;
        if body != Some(len)
            || (kind == IndexKind::Checkpoint && tracks != 0)
            || (!paged && rows_len != 0)
        {
            return Err(bad);
        }
        let dir = Rows::<TRACK_LEN>::new(bytes.get(dir_at..dir_end).ok_or(bad)?, track_len);
        // the rows each list states, bounded by the bytes they fill
        let mut page_rows = 0usize;
        let mut stretch_rows = 0usize;
        for t in dir.iter().map(TrackList::decode) {
            let count = crate::FromFile::new(t.count).within(entries)?;
            let n = crate::FromFile::new(t.stretches)
                .within(rows_len.checked_div(stretch_len).ok_or(bad)?)?;
            page_rows = page_rows
                .checked_add(pages_of(count, page_entries))
                .ok_or(bad)?;
            stretch_rows = stretch_rows.checked_add(n).ok_or(bad)?;
        }
        let stretches_at = page_rows
            .checked_mul(page_len)
            .and_then(|n| n.checked_add(dir_end))
            .ok_or(bad)?;
        if stretch_rows
            .checked_mul(stretch_len)
            .and_then(|n| n.checked_add(stretches_at))
            != Some(entries_at)
        {
            return Err(bad);
        }
        // the rows are held when the bytes reach the entries
        let rows_read = bytes.len() >= entries_at;
        let held = |from: usize, to: usize| bytes.get(from..to).filter(|_| rows_read);
        let pages = Rows::new(held(dir_end, stretches_at).unwrap_or_default(), page_len);
        let stretches = Rows::new(
            held(stretches_at, entries_at).unwrap_or_default(),
            stretch_len,
        );
        let ix = IndexBlock {
            bytes,
            len,
            entries_at,
            entry_len,
            entries,
            dir,
            pages,
            rows_at: dir_end,
            page_rows,
            stretches,
            stretches_at,
            stretch_rows,
            page_entries,
            kind,
            self_offset: le_u64(bytes, 40).ok_or(bad)?,
            prev: le_u64(bytes, 48).ok_or(bad)?,
        };
        // the lists run back to back over the entries, ascending track id, and their pages and stretches over theirs
        let mut next = 0usize;
        let mut next_page = 0usize;
        let mut next_stretch = 0usize;
        let mut prev_id = None;
        for t in ix.tracks() {
            let first = crate::FromFile::new(t.first).within(ix.entries)?;
            let first_page = crate::FromFile::new(t.first_page).within(ix.page_rows)?;
            let first_stretch = crate::FromFile::new(t.first_stretch).within(ix.stretch_rows)?;
            if first != next
                || first_page != next_page
                || first_stretch != next_stretch
                || prev_id.is_some_and(|p| p >= t.track_id)
                || (!t.stretches_known && t.stretches != 0)
            {
                return Err(bad);
            }
            let count = crate::FromFile::new(t.count).within(ix.entries)?;
            next = next
                .checked_add(count)
                .filter(|n| *n <= ix.entries)
                .ok_or(bad)?;
            next_page = next_page
                .checked_add(pages_of(count, ix.page_entries))
                .filter(|n| *n <= ix.page_rows)
                .ok_or(bad)?;
            next_stretch = next_stretch
                .checked_add(crate::FromFile::new(t.stretches).within(ix.stretch_rows)?)
                .filter(|n| *n <= ix.stretch_rows)
                .ok_or(bad)?;
            prev_id = Some(t.track_id);
        }
        if (kind == IndexKind::Final && next != entries)
            || next_page != ix.page_rows
            || next_stretch != ix.stretch_rows
        {
            return Err(bad);
        }
        if rows_read {
            for t in ix.tracks() {
                let (from, n) = ix.rows_range(&t);
                let rows = bytes.get(from..from.saturating_add(n)).ok_or(bad)?;
                if CRC.checksum(rows) != t.rows_crc {
                    return Err(IndexError::BadEntries);
                }
                let (from, n) = ix.stretches_range(&t);
                let rows = bytes.get(from..from.saturating_add(n)).ok_or(bad)?;
                if CRC.checksum(rows) != t.stretches_crc {
                    return Err(IndexError::BadEntries);
                }
            }
        }
        Ok(ix)
    }

    pub fn kind(&self) -> IndexKind {
        self.kind
    }

    /// Where this block starts in its piece.
    pub fn self_offset(&self) -> u64 {
        self.self_offset
    }

    /// The previous index block of the same kind in the piece.
    pub fn prev(&self) -> Option<u64> {
        Some(self.prev).filter(|o| *o != NONE)
    }

    /// The block's whole length.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }

    pub fn entry_count(&self) -> usize {
        self.entries
    }

    /// Where entry `i` starts in the block; None past the end of the entries.
    pub fn entry_offset(&self, i: usize) -> Option<usize> {
        if i > self.entries {
            return None;
        }
        // at most entries_at + entries × entry_len, the block's length less its CRC
        i.checked_mul(self.entry_len)?.checked_add(self.entries_at)
    }

    /// Bytes of one entry in this block.
    pub fn entry_len(&self) -> usize {
        self.entry_len
    }

    /// Entry `i`, None past the last or when only the head was read.
    pub fn entry(&self, i: usize) -> Option<IndexEntry> {
        self.entry_bytes(i).map(IndexEntry::decode)
    }

    /// The first [ENTRY_LEN] bytes of entry `i`, None past the last or when only the head was read.
    fn entry_bytes(&self, i: usize) -> Option<&'b [u8; ENTRY_LEN]> {
        if i >= self.entries {
            return None;
        }
        let at = self.entry_offset(i)?;
        self.bytes
            .get(at..at.checked_add(self.entry_len)?)?
            .first_chunk::<ENTRY_LEN>()
    }

    /// Every entry; none when only the head was read.
    pub fn entries(&self) -> impl Iterator<Item = IndexEntry> + '_ {
        (0..self.entries).map_while(|i| self.entry(i))
    }

    /// The directory of a final index, ascending track id.
    pub fn tracks(&self) -> impl Iterator<Item = TrackList> + 'b {
        self.dir.iter().map(TrackList::decode)
    }

    /// The directory entry of `track_id`, by binary search.
    pub fn track(&self, track_id: TrackId) -> Option<TrackList> {
        let i = self
            .dir
            .find(&track_id, |t| TrackList::decode(t).track_id)?;
        self.dir.get(i).map(TrackList::decode)
    }

    /// Where `list`'s entries are in the block: offset and length in bytes. A list of this block's directory is
    /// within its entries; the range of any other list saturates past the block, and [Self::track_entries] refuses
    /// it.
    pub fn track_range(&self, list: &TrackList) -> (usize, usize) {
        (
            u32_len(list.first)
                .saturating_mul(self.entry_len)
                .saturating_add(self.entries_at),
            u32_len(list.count).saturating_mul(self.entry_len),
        )
    }

    /// The entries of `list` from their bytes ([Self::track_range]), checked against the list's CRC and the block's
    /// entry count, each checked as [Self::read] checks it, in file order ([IndexError::BadEntries] for entries that
    /// name one block twice or blocks that overlap).
    pub fn track_entries<'e>(
        &self,
        list: &TrackList,
        bytes: &'e [u8],
    ) -> Result<impl Iterator<Item = IndexEntry> + 'e, IndexError> {
        let first = crate::FromFile::new(list.first).within(self.entries)?;
        let count = crate::FromFile::new(list.count).within(self.entries)?;
        if first
            .checked_add(count)
            .is_none_or(|end| end > self.entries)
        {
            return Err(IndexError::BadEntries);
        }
        let (_, n) = self.track_range(list);
        if bytes.len() != n || CRC.checksum(bytes) != list.crc {
            return Err(IndexError::BadEntries);
        }
        self.checked_entries(bytes)
    }
}

impl<'b> IndexBlock<'b> {
    /// Entries per page of a final index; 0 in a checkpoint, which has no pages.
    pub fn entries_per_page(&self) -> usize {
        self.page_entries
    }

    /// Pages of `list`: none for a list of no entries or a checkpoint.
    pub fn page_count(&self, list: &TrackList) -> usize {
        pages_of(u32_len(list.count), self.page_entries)
    }

    /// Where `list`'s page rows are in the block: offset and length in bytes. The range of a list of another block
    /// saturates past the block, and [Self::page_rows] refuses it.
    pub fn rows_range(&self, list: &TrackList) -> (usize, usize) {
        (
            u32_len(list.first_page)
                .saturating_mul(self.pages.stride())
                .saturating_add(self.rows_at),
            self.page_count(list).saturating_mul(self.pages.stride()),
        )
    }

    /// The page rows of `list` from their bytes ([Self::rows_range]), checked against the list's rows CRC
    /// ([IndexError::BadEntries] else), its first page first.
    pub fn page_rows<'e>(
        &self,
        list: &TrackList,
        bytes: &'e [u8],
    ) -> Result<impl Iterator<Item = PageRow> + 'e, IndexError> {
        let first = crate::FromFile::new(list.first_page).within(self.page_rows)?;
        if first
            .checked_add(self.page_count(list))
            .is_none_or(|end| end > self.page_rows)
        {
            return Err(IndexError::BadEntries);
        }
        let (_, n) = self.rows_range(list);
        if bytes.len() != n || CRC.checksum(bytes) != list.rows_crc {
            return Err(IndexError::BadEntries);
        }
        let rows = Rows::<PAGE_LEN>::new(bytes, self.pages.stride());
        Ok(rows.iter().map(PageRow::decode))
    }

    /// The page rows of `list`, its first page first; none for a list of another block, or when the rows weren't
    /// read ([Self::read_head]).
    pub fn pages(&self, list: &TrackList) -> impl Iterator<Item = PageRow> + 'b {
        let first = u32_len(list.first_page);
        let rows = first
            .checked_add(self.page_count(list))
            .and_then(|end| self.pages.slice(first, end))
            .unwrap_or_default();
        rows.iter().map(PageRow::decode)
    }

    /// Where page `page` of `list` is in the block: offset and length in bytes, and its entries; None past its last
    /// page.
    pub fn page_range(&self, list: &TrackList, page: usize) -> Option<(usize, usize, usize)> {
        let count = u32_len(list.count);
        let first = page.checked_mul(self.page_entries)?;
        let n = count.checked_sub(first)?.min(self.page_entries);
        if n == 0 {
            return None;
        }
        let (from, _) = self.track_range(list);
        let at = first.checked_mul(self.entry_len)?.checked_add(from)?;
        Some((at, n.checked_mul(self.entry_len)?, n))
    }

    /// The entries of page `page` of `list` from their bytes ([Self::page_range]), checked against the page's row: its
    /// CRC and every bound it states. Each entry is checked as [Self::read] checks it, in file order
    /// ([IndexError::BadEntries] else, and when the rows weren't read: [Self::read_head]).
    pub fn page_entries<'e>(
        &self,
        list: &TrackList,
        page: usize,
        bytes: &'e [u8],
    ) -> Result<impl Iterator<Item = IndexEntry> + 'e, IndexError> {
        let row = self.pages(list).nth(page).ok_or(IndexError::BadEntries)?;
        let (_, n, _) = self.page_range(list, page).ok_or(IndexError::BadEntries)?;
        if bytes.len() != n {
            return Err(IndexError::BadEntries);
        }
        page_entries(row, self.entry_len, bytes)
    }

    /// The entries in `bytes`, each checked as [Self::read] checks it, in file order.
    fn checked_entries<'e>(
        &self,
        bytes: &'e [u8],
    ) -> Result<impl Iterator<Item = IndexEntry> + 'e, IndexError> {
        checked_entries(bytes, self.entry_len)
    }

    /// Whether the rows of `list`'s pages are those of its entries `bytes`, all of them.
    fn check_pages(&self, list: &TrackList, bytes: &[u8]) -> Result<(), IndexError> {
        let page_len = self.page_entries.saturating_mul(self.entry_len);
        let mut rows = self.pages(list);
        if page_len > 0 {
            for page in bytes.chunks(page_len) {
                if rows.next() != Some(PageRow::of_entries(page, self.entry_len)) {
                    return Err(IndexError::BadEntries);
                }
            }
        }
        match rows.next() {
            None => Ok(()),
            Some(_) => Err(IndexError::BadEntries),
        }
    }
}

/// The entries of a page in `bytes`, `entry_len` bytes each (as its index block states, at least [ENTRY_LEN]),
/// checked against `row`: its CRC and every bound it states. Each entry is checked as [IndexBlock::read] checks it,
/// in file order ([IndexError::BadEntries] else).
pub(crate) fn page_entries(
    row: PageRow,
    entry_len: usize,
    bytes: &[u8],
) -> Result<impl Iterator<Item = IndexEntry> + '_, IndexError> {
    if entry_len < ENTRY_LEN
        || bytes.len().checked_rem(entry_len) != Some(0)
        || PageRow::of_entries(bytes, entry_len) != row
    {
        return Err(IndexError::BadEntries);
    }
    checked_entries(bytes, entry_len)
}

/// The entries in `bytes`, `entry_len` bytes each, each checked as [IndexBlock::read] checks it, in file order.
fn checked_entries(
    bytes: &[u8],
    entry_len: usize,
) -> Result<impl Iterator<Item = IndexEntry> + '_, IndexError> {
    // an entry_len below ENTRY_LEN reads no entry: a head refuses it before
    let entry = |e: &[u8]| e.first_chunk::<ENTRY_LEN>().copied();
    let mut prev = None;
    for e in bytes.chunks_exact(entry_len.max(1)).filter_map(entry) {
        let e = IndexEntry::read(&e)?;
        if !in_file_order(prev.iter().chain([&e])) {
            return Err(IndexError::BadEntries);
        }
        prev = Some(e);
    }
    Ok(bytes
        .chunks_exact(entry_len.max(1))
        .filter_map(entry)
        .map(|e| IndexEntry::decode(&e)))
}

/// When a writer places a checkpoint index block.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IndexPolicy {
    /// After at least this many bytes of blocks since the previous checkpoint (the rescan a crash costs); 0: never.
    pub bytes: exact_units::Bytes<u64>,
    /// Also when blocks wait unlisted and the previous checkpoint is this long ago, at a block or a writer's tick;
    /// None by default, since a checkpoint placed by time makes the bytes depend on it.
    pub interval: Option<core::time::Duration>,
    /// Most state entries a piece lists, one per state record ([STATE_ENTRIES_MAX]): a write that would list more
    /// is refused ([IndexError::StateEntries]).
    pub state_entries_max: exact_units::Count<exact_units::units::Entry, u64>,
    /// Entries per page of the final index ([PageRow]), 1 to [INDEX_PAGE_ENTRIES_MAX]; [DEFAULT_PAGE_ENTRIES] by
    /// default. Fewer make a range lookup read less, more make the page rows shorter.
    pub page_entries: exact_units::Count<exact_units::units::Entry, u32>,
}

/// State entries a piece lists by default ([IndexPolicy::state_entries_max]), each [ENTRY_LEN] bytes of final index.
pub const STATE_ENTRIES_MAX: exact_units::Count<exact_units::units::Entry, u64> =
    exact_units::Count::new(1 << 20);

impl IndexPolicy {
    /// No checkpoints; the final index is still written at the close.
    pub const NONE: Self = Self {
        bytes: exact_units::Bytes::new(0),
        interval: None,
        state_entries_max: STATE_ENTRIES_MAX,
        page_entries: DEFAULT_PAGE_ENTRIES,
    };
}

impl Default for IndexPolicy {
    fn default() -> Self {
        Self {
            bytes: DEFAULT_CHECKPOINT_BYTES,
            interval: None,
            state_entries_max: STATE_ENTRIES_MAX,
            page_entries: DEFAULT_PAGE_ENTRIES,
        }
    }
}

/// Default of [IndexPolicy::bytes]: 4 MiB.
pub const DEFAULT_CHECKPOINT_BYTES: exact_units::Bytes<u64> = exact_units::Bytes::new(4 << 20);

#[cfg(feature = "alloc")]
mod build;
#[cfg(feature = "alloc")]
pub(crate) use build::{ChunkExtras, Indexer, TrackIdent, next_starts};

mod rows;
pub use rows::RowLens;
use rows::{Rows, put_row};

mod stretches;
pub(crate) use stretches::is_stretched;
pub use stretches::{STRETCH_LEN, STRETCH_SCALE_LEN_MAX, StretchRow, TrackStretches};
use stretches::{TRACK_STRETCHES, stretch_count, stretches_fit};

#[cfg(test)]
mod tests;
