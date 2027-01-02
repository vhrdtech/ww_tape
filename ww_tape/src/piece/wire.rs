//! The fixed layouts of a piece head, a close record, a tail and an append head as structs of little-endian fields,
//! read and written in place: the [module docs](super) lay them out, each after the block header.

use zerocopy::little_endian::{I64, U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::{
    APPEND_HEAD_LEN, CLOSE_FIXED_LEN, CLOSE_TRACK_LEN, HEAD_FIXED_LEN, HEAD_TRACK_LEN,
    HOLE_ROW_LEN, REMOVED_ROW_LEN, SHORT_LEN, TAIL_LEN,
};
use crate::{CRC_LEN, HEADER_LEN};

/// A piece head's fixed part, bytes 32..152.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct HeadLayout {
    pub(super) id: [u8; 16],
    pub(super) owner: [u8; 32],
    pub(super) seq: U64,
    pub(super) flags: U32,
    pub(super) prev_session: U32,
    pub(super) prev_hash: [u8; 32],
    pub(super) prev_id: [u8; 16],
    pub(super) row_len: U16,
    pub(super) integrity: u8,
    pub(super) reserved: u8,
    /// Ranges of ended numbers after the rows, in a head of [super::ENDED_HEAD_VERSION]
    pub(super) ended: U16,
    pub(super) reserved_end: [u8; 2],
}

/// A piece head's track row.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct HeadRow {
    pub(super) track_id: U64,
    pub(super) number: U32,
    pub(super) flags: U32,
    pub(super) next_item: U64,
    pub(super) from_tick: I64,
    pub(super) owner: [u8; 32],
    pub(super) hash: [u8; 32],
}

/// A close record's fixed part, bytes 32..192.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct CloseLayout {
    pub(super) reason: u8,
    pub(super) final_kind: u8,
    pub(super) row_len: U16,
    pub(super) removed_row_len: U16,
    pub(super) reserved: [u8; 2],
    pub(super) hash: [u8; 32],
    pub(super) checkpoint: U64,
    pub(super) final_index: U64,
    pub(super) prev: U64,
    pub(super) id: [u8; 16],
    pub(super) next: [u8; 16],
    pub(super) owner: [u8; 32],
    pub(super) seq: U64,
    pub(super) flags: U32,
    pub(super) padding: U32,
    pub(super) summary_at: U64,
    pub(super) summary_len: U32,
    pub(super) removed: U32,
}

/// What a short close holds after a close's fixed part, bytes 192..208.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct ShortLayout {
    pub(super) base: U64,
    pub(super) number: U32,
    pub(super) tracks: U32,
}

/// A close record's track row.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct CloseRow {
    pub(super) track_id: U64,
    pub(super) number: U32,
    pub(super) chunks: U32,
    pub(super) first_item: U64,
    pub(super) items: U64,
    pub(super) first_tick: I64,
    pub(super) last_tick: I64,
    pub(super) latest_end: I64,
    pub(super) owner: [u8; 32],
    pub(super) hash: [u8; 32],
    pub(super) records: U64,
    pub(super) flags: U32,
    pub(super) reserved: U32,
}

/// A close record's removed-piece row.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct RemovedRow {
    pub(super) seq: U64,
    pub(super) id: [u8; 16],
    pub(super) hash: [u8; 32],
}

/// The row of a hole of removed pieces, in a close with holes.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct HoleRow {
    pub(super) first: U64,
    pub(super) last: U64,
    pub(super) first_id: [u8; 16],
    pub(super) last_id: [u8; 16],
    pub(super) hash: [u8; 32],
}

/// A tail's body, bytes 32..160.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct TailLayout {
    pub(super) piece_len: U64,
    pub(super) close_offset: U64,
    pub(super) close_len: U32,
    pub(super) reason: u8,
    pub(super) flags: u8,
    pub(super) reserved: U16,
    pub(super) hash: [u8; 32],
    pub(super) id: [u8; 16],
    pub(super) next: [u8; 16],
    pub(super) owner: [u8; 32],
    pub(super) seq: U64,
}

/// An append head's body, bytes 32..80.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct AppendLayout {
    pub(super) close_offset: U64,
    pub(super) tail_offset: U64,
    pub(super) hash: [u8; 32],
}

const _: () = {
    assert!(
        size_of::<HeadLayout>() == HEAD_FIXED_LEN,
        "a piece head's fixed part is 120 bytes"
    );
    assert!(
        size_of::<HeadRow>() == HEAD_TRACK_LEN,
        "a head row is 96 bytes"
    );
    assert!(
        size_of::<CloseLayout>() == CLOSE_FIXED_LEN,
        "a close's fixed part is 160 bytes"
    );
    assert!(
        size_of::<ShortLayout>() == SHORT_LEN,
        "what a short close holds more is 16 bytes"
    );
    assert!(
        size_of::<CloseRow>() == CLOSE_TRACK_LEN,
        "a close row is 136 bytes"
    );
    assert!(
        size_of::<RemovedRow>() == REMOVED_ROW_LEN,
        "a removed-piece row is 56 bytes"
    );
    assert!(
        size_of::<HoleRow>() == HOLE_ROW_LEN,
        "a hole row is 80 bytes"
    );
    assert!(
        HEADER_LEN + size_of::<TailLayout>() + CRC_LEN == TAIL_LEN,
        "a tail is its header, body and CRC"
    );
    assert!(
        HEADER_LEN + size_of::<AppendLayout>() + CRC_LEN == APPEND_HEAD_LEN,
        "an append head is its header, body and CRC"
    );
};

/// The fixed part after the header of the block `b`, in place.
pub(super) fn fixed<T: FromBytes + KnownLayout + Immutable + Unaligned>(b: &[u8]) -> Option<&T> {
    T::ref_from_prefix(b.get(HEADER_LEN..)?)
        .ok()
        .map(|(t, _)| t)
}

/// [fixed], to write.
pub(super) fn fixed_mut<T: FromBytes + IntoBytes + KnownLayout + Unaligned>(
    b: &mut [u8],
) -> Option<&mut T> {
    T::mut_from_prefix(b.get_mut(HEADER_LEN..)?)
        .ok()
        .map(|(t, _)| t)
}
