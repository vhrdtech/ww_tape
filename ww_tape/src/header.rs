//! The block header as a struct of little-endian fields, read and written in place: the [crate docs](crate) lay it
//! out.

use zerocopy::little_endian::{U16, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::{BlockId, HEADER_LEN, SessionTag};

/// The [HEADER_LEN] bytes at the start of every block.
#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned, Copy, Clone)]
#[repr(C)]
pub(crate) struct Header {
    pub(crate) magic: [u8; 4],
    pub(crate) version: u8,
    pub(crate) kind: u8,
    pub(crate) flags: U16,
    /// The whole block, header and CRC included.
    pub(crate) len: U32,
    pub(crate) count: U32,
    pub(crate) seq: U64,
    pub(crate) session: U32,
    /// A chunk or index block's head CRC, else 0.
    pub(crate) head_crc: U32,
}

const _: () = assert!(size_of::<Header>() == HEADER_LEN, "a header is 32 bytes");

impl Header {
    /// The header at the start of `bytes`, in place; None when they are shorter.
    pub(crate) fn of(bytes: &[u8]) -> Option<&Self> {
        Self::ref_from_prefix(bytes).ok().map(|(h, _)| h)
    }

    /// [Self::of], to write.
    pub(crate) fn of_mut(bytes: &mut [u8]) -> Option<&mut Self> {
        Self::mut_from_prefix(bytes).ok().map(|(h, _)| h)
    }

    /// The bytes before the head CRC, which it covers.
    pub(crate) fn before_crc(&self) -> &[u8; HEADER_LEN - 4] {
        let [before @ .., _, _, _, _]: &[u8; HEADER_LEN] = zerocopy::transmute_ref!(self);
        before
    }

    /// The block's session and seq.
    pub(crate) fn id(&self) -> BlockId {
        BlockId::new(SessionTag::from_u32(self.session.get()), self.seq.get())
    }

    /// Give the block the session and seq of `id`.
    pub(crate) fn set_id(&mut self, id: BlockId) {
        self.seq = U64::new(id.seq);
        self.session = U32::new(id.session.get());
    }
}
