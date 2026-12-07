//! The head of a summary block as a struct of little-endian fields, read and written in place: the
//! [module docs](super) lay it out.

use zerocopy::little_endian::{I64, U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::SCALE_AT;

/// A summary block's bytes 0..96: the block header, whose last 4 bytes describe a series' element, and the head.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C)]
pub(super) struct HeadLayout {
    /// The block header before its last 4 bytes, written by [put_header](crate::put_header).
    pub(super) header: [u8; 28],
    pub(super) described: [u8; 4],
    pub(super) track_id: U64,
    pub(super) track_number: U32,
    pub(super) tree: u8,
    pub(super) level: u8,
    pub(super) node_shift: u8,
    pub(super) element: u8,
    pub(super) fields: U16,
    pub(super) channels: U16,
    pub(super) scale_len: U16,
    /// Reserved, 0.
    pub(super) first_channel: U16,
    pub(super) first_item: U64,
    pub(super) items: U64,
    pub(super) first_tick: I64,
    pub(super) last_tick: I64,
    pub(super) latest_end: I64,
}

const _: () = assert!(
    size_of::<HeadLayout>() == SCALE_AT,
    "a summary head ends where its scale starts"
);
