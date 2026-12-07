//! The fixed layouts of an index block as structs of little-endian fields, read and written in place.
//!
//! Each struct is exactly the bytes this build writes and the fewest it reads (the [module docs](super) lay them
//! out); a longer row of a later writer is read by its first bytes ([Rows](super::Rows)). zerocopy derives their
//! byte conversions, so no offset is written by hand and no code of this crate is `unsafe`.

use zerocopy::little_endian::{I64, U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::{ENTRY_LEN, INDEX_FIXED_LEN, LIST_LEN, PAGE_LEN, STRETCH_LEN, STRETCH_SCALE_LEN_MAX};

/// The fixed part of an index head, bytes 32..72 of the block.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Copy, Clone)]
#[repr(C)]
pub(super) struct HeadLayout {
    /// Where the entries start, from the block start.
    pub(super) entries_at: U32,
    /// Lists in the directory, 0 in a checkpoint.
    pub(super) lists: U32,
    pub(super) self_offset: U64,
    /// The previous index block of the piece, [NONE](super::NONE) for none.
    pub(super) prev: U64,
    pub(super) kind: u8,
    /// None yet: 0.
    pub(super) flags: u8,
    pub(super) entry_len: U16,
    /// Entries per page, 0 in a checkpoint.
    pub(super) page_entries: U32,
    pub(super) dir_at: U16,
    pub(super) list_len: U16,
    pub(super) page_len: U16,
    pub(super) stretch_len: U16,
}

/// The first [ENTRY_LEN] bytes of an index entry.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Copy, Clone)]
#[repr(C)]
pub(super) struct EntryLayout {
    pub(super) offset: U64,
    pub(super) len: U32,
    pub(super) kind: u8,
    pub(super) level: u8,
    pub(super) tree: u8,
    pub(super) flags: u8,
    pub(super) track_id: U64,
    pub(super) number: U32,
    pub(super) second: U32,
    pub(super) first_item: U64,
    pub(super) count: U64,
    pub(super) first_tick: I64,
    pub(super) last_tick: I64,
    pub(super) latest_end: I64,
    /// A range's smallest value, a tile number's low half, a key's head.
    pub(super) low: U64,
    /// A range's largest value, a tile number's high half, a key's hash.
    pub(super) high: U64,
    pub(super) unit: [u8; 32],
}

/// The first [LIST_LEN] bytes of a list of a final index's directory.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Copy, Clone)]
#[repr(C)]
pub(super) struct ListLayout {
    pub(super) track_id: U64,
    pub(super) kind: u8,
    pub(super) tree: u8,
    pub(super) level: u8,
    /// 0.
    pub(super) reserved: u8,
    pub(super) state_track: U32,
    pub(super) first: U32,
    pub(super) count: U32,
    pub(super) crc: U32,
    pub(super) first_page: U32,
    pub(super) rows_crc: U32,
    pub(super) flags: U32,
    pub(super) first_stretch: U32,
    pub(super) stretches: U32,
    pub(super) stretches_crc: U32,
}

/// The first [PAGE_LEN] bytes of a page row of a final index.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Copy, Clone)]
#[repr(C)]
pub(super) struct PageLayout {
    pub(super) crc: U32,
    pub(super) flags: U32,
    pub(super) first_item: U64,
    pub(super) end_item: U64,
    pub(super) first_tick: I64,
    pub(super) last_tick: I64,
    pub(super) latest_end: I64,
    pub(super) range_low: U64,
    pub(super) range_high: U64,
    pub(super) kept: U32,
    pub(super) copies: U32,
    pub(super) gaps: U32,
    pub(super) largest: U32,
    pub(super) items: U64,
    pub(super) bytes: U64,
    pub(super) step: U64,
    pub(super) number: U32,
    pub(super) puts: U32,
}

/// The first [STRETCH_LEN] bytes of a stretch row of a final index.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Copy, Clone)]
#[repr(C)]
pub(super) struct StretchLayout {
    pub(super) first_item: U64,
    pub(super) end_item: U64,
    pub(super) first_tick: I64,
    pub(super) last_tick: I64,
    pub(super) grid_index: U64,
    pub(super) grid_tick: I64,
    pub(super) scale_len: u8,
    /// The scale's shrink_wrap bytes, zero past its length.
    pub(super) scale: [u8; STRETCH_SCALE_LEN_MAX],
}

const _: () = {
    assert!(
        size_of::<HeadLayout>() == INDEX_FIXED_LEN,
        "the fixed head is 40 bytes"
    );
    assert!(
        size_of::<EntryLayout>() == ENTRY_LEN,
        "an entry is 120 bytes"
    );
    assert!(size_of::<ListLayout>() == LIST_LEN, "a list is 52 bytes");
    assert!(
        size_of::<PageLayout>() == PAGE_LEN,
        "a page row is 112 bytes"
    );
    assert!(
        size_of::<StretchLayout>() == STRETCH_LEN,
        "a stretch row is 64 bytes"
    );
};
