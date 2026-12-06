use alloc::vec;
use alloc::vec::Vec;

use super::super::TapeWriter;
use crate::piece::{Integrity, OwnerId, PieceHead, PieceId, PieceIdent};
use crate::sink::MemSink;
use crate::{BlockId, BlockKind, SessionTag, SyncPolicy, TapeReader};

/// A block of kind `kind` with a body of 40 bytes and its CRC over the whole block, as block `id`.
fn unknown_block(kind: u8, id: BlockId) -> Vec<u8> {
    let len = crate::HEADER_LEN + 40 + crate::CRC_LEN;
    let mut b = vec![0u8; len];
    b[..4].copy_from_slice(&crate::MAGIC);
    b[4] = crate::VERSION;
    b[5] = kind;
    b[8..12].copy_from_slice(&u32::try_from(len).unwrap().to_le_bytes());
    b[16..24].copy_from_slice(&id.seq.to_le_bytes());
    b[24..28].copy_from_slice(&id.session.get().to_le_bytes());
    for (i, x) in b[crate::HEADER_LEN..len - 4].iter_mut().enumerate() {
        *x = i as u8;
    }
    let crc = crate::CRC.checksum(&b[..len - 4]);
    b[len - 4..].copy_from_slice(&crc.to_le_bytes());
    b
}

/// A piece of `level` holding a block of kind `kind`, one this build doesn't know or an index block of a kind it
/// doesn't know (byte 56), its CRC checked, as a later writer writes it.
fn written(kind: u8, level: Integrity) -> Vec<u8> {
    let owner = OwnerId([3; 32]);
    let head = PieceHead {
        ident: PieceIdent {
            id: PieceId::first(&owner),
            owner,
            seq: 0,
        },
        prev: None,
        prev_session: SessionTag::NONE,
        integrity: level,
        unlisted_keys_unknown: false,
    };
    let mut w = TapeWriter::create_on(MemSink::<u64>::new(), SyncPolicy::None);
    w.set_session(SessionTag::writable(0x5ea1)).unwrap();
    w.begin_piece(&head, &[]).unwrap();
    let id = w.next_id();
    w.write_own(&unknown_block(kind, id)).unwrap();
    let tape = w.sink().tape();
    w.close().unwrap();
    tape.to_vec().unwrap()
}

/// A seal copies a block of a kind it doesn't know as it is when its CRC is checked (bit 3 clear): such a piece of
/// each level seals to the piece written at Full, which verifies with the block listed.
#[test]
fn a_seal_copies_a_checked_block_of_an_unknown_kind() {
    sealed_as_full(0xee);
    let full = written(0xee, Integrity::Full);
    let entries = TapeReader::open(&full[..]).unwrap().entries(0).unwrap();
    assert!(entries.iter().any(|e| e.kind == BlockKind::from_u8(0xee)));
}

/// An index block of a kind the seal doesn't know (byte 56, here 24) is copied as it is, not taken for the piece's
/// end; like a checkpoint, it isn't listed.
#[test]
fn a_seal_copies_an_index_of_an_unknown_kind() {
    let kind = BlockKind::Index.to_u8();
    assert_eq!(
        unknown_block(kind, BlockId::new(SessionTag::NONE, 0))[56],
        24
    );
    sealed_as_full(kind);
    // the piece cut before its final index: a scan meets the index and names its kind
    let full = written(kind, Integrity::Full);
    let r = TapeReader::open(&full[..]).unwrap();
    let fin = r.pieces()[0].close.as_ref().unwrap().0.final_index.unwrap();
    let open = TapeReader::open(&full[..usize::try_from(fin).unwrap()]).unwrap();
    assert_eq!(open.pieces()[0].unknown_index, Some(24));
}

/// Each level of the piece [written] with a block of `kind` seals to it written at Full.
fn sealed_as_full(kind: u8) {
    let full = written(kind, Integrity::Full);
    let r = TapeReader::open(&full[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    for level in [Integrity::CrcOnly, Integrity::None] {
        let bytes = written(kind, level);
        assert!(bytes != full, "{level:?}");
        let len = u64::try_from(bytes.len()).unwrap();
        let (sealed, out) =
            TapeWriter::seal_on(&bytes, (0, len), MemSink::<u64>::new(), None).unwrap();
        assert_eq!(sealed.was, level);
        assert!(out.tape().to_vec().unwrap() == full, "{level:?}");
    }
}

/// The piece [written] of `level`, its final index rekinded to `kind` and its close naming that kind, as a later
/// writer of another final index ends a piece.
fn with_final_of_kind(level: Integrity, kind: u8) -> Vec<u8> {
    let mut bytes = written(0xee, level);
    let r = TapeReader::open(&bytes[..]).unwrap();
    let p = &r.pieces()[0];
    let fin = usize::try_from(p.close.as_ref().unwrap().0.final_index.unwrap()).unwrap();
    let close = usize::try_from(p.close_offset.unwrap()).unwrap();
    let len =
        |b: &[u8], at: usize| u32::from_le_bytes(b[at + 8..at + 12].try_into().unwrap()) as usize;
    bytes[fin + 56] = kind;
    let n = len(&bytes, fin);
    crate::index::seal(&mut bytes[fin..fin + n]);
    assert_eq!(bytes[close + 33], 1);
    bytes[close + 33] = kind;
    let n = len(&bytes, close);
    crate::index::seal(&mut bytes[close..close + n]);
    bytes
}

/// A seal of a piece whose close names a final index of a kind this build doesn't know writes its own end in its
/// place: each level seals to the piece written at Full, its final index of kind 1.
#[test]
fn a_seal_writes_its_own_end_over_a_final_index_of_an_unknown_kind() {
    let full = written(0xee, Integrity::Full);
    for level in [Integrity::CrcOnly, Integrity::None] {
        let bytes = with_final_of_kind(level, 7);
        let r = TapeReader::open(&bytes[..]).unwrap();
        assert_eq!(r.pieces()[0].unknown_index, Some(7), "{level:?}");
        let len = u64::try_from(bytes.len()).unwrap();
        let (sealed, out) =
            TapeWriter::seal_on(&bytes, (0, len), MemSink::<u64>::new(), None).unwrap();
        assert_eq!(sealed.was, level);
        assert!(out.tape().to_vec().unwrap() == full, "{level:?}");
    }
}
