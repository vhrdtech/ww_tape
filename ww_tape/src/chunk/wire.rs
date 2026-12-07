//! The fixed layouts of a chunk head as structs of little-endian fields, read and written in place: the
//! [module docs](super) lay them out.

use zerocopy::little_endian::{I64, U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::{CHUNK_FIXED_LEN, CHUNK_HEAD_PREFIX, COLUMN_ENTRY_LEN, SERIES_GRID_LEN};
use crate::{HEADER_LEN, Header};

/// The first [CHUNK_HEAD_PREFIX] bytes of a chunk block: what [ChunkHead::head_len](super::ChunkHead::head_len)
/// reads.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct PrefixLayout {
    pub(super) header: Header,
    /// Where the payload starts, from the block start.
    pub(super) payload_at: U32,
}

/// The block header and the fixed part of a chunk head, bytes 0..84.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct HeadLayout {
    pub(super) header: Header,
    pub(super) fixed: FixedLayout,
}

/// The fixed part of a chunk head, bytes 32..84.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct FixedLayout {
    pub(super) payload_at: U32,
    pub(super) track_number: U32,
    pub(super) track_id: U64,
    pub(super) first_item: U64,
    pub(super) first_tick: I64,
    pub(super) last_tick: I64,
    pub(super) latest_end: I64,
    pub(super) shift: u8,
    pub(super) columns: u8,
    /// An events chunk's time mode, a series chunk's count of fixed axes.
    pub(super) mode: u8,
    /// An events chunk's end mode, a series chunk's overview level.
    pub(super) end: u8,
}

/// A series chunk's grid before its scale bytes, bytes 84..101.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct GridLayout {
    pub(super) grid_index: U64,
    pub(super) grid_tick: I64,
    pub(super) scale_len: u8,
}

/// One entry of the column table.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Debug)]
#[repr(C)]
pub(super) struct ColumnEntry {
    pub(super) kind: u8,
    pub(super) codec: u8,
    pub(super) param: U16,
    /// From the payload start.
    pub(super) offset: U32,
}

const _: () = {
    assert!(
        size_of::<PrefixLayout>() == CHUNK_HEAD_PREFIX,
        "the prefix is the header and the payload offset"
    );
    assert!(
        size_of::<FixedLayout>() == CHUNK_FIXED_LEN,
        "the fixed part is 52 bytes"
    );
    assert!(
        size_of::<HeadLayout>() == HEADER_LEN + CHUNK_FIXED_LEN,
        "the head's fixed bytes are 84"
    );
    assert!(
        size_of::<GridLayout>() == SERIES_GRID_LEN,
        "a grid before its scale is 17 bytes"
    );
    assert!(
        size_of::<ColumnEntry>() == COLUMN_ENTRY_LEN,
        "a column entry is 8 bytes"
    );
};
