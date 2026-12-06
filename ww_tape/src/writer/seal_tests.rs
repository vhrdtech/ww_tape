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

/// A piece of `level` holding a block of a kind this build doesn't know, its CRC checked, as a later writer writes it.
fn written(level: Integrity) -> Vec<u8> {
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
    w.write_own(&unknown_block(0xee, id)).unwrap();
    let tape = w.sink().tape();
    w.close().unwrap();
    tape.to_vec().unwrap()
}

/// A seal copies a block of a kind it doesn't know as it is when its CRC is checked (bit 3 clear): such a piece of
/// each level seals to the piece written at Full, which verifies with the block listed.
#[test]
fn a_seal_copies_a_checked_block_of_an_unknown_kind() {
    let full = written(Integrity::Full);
    let r = TapeReader::open(&full[..]).unwrap();
    assert!(r.verify(0).unwrap().holds);
    let entries = r.entries(0).unwrap();
    assert!(entries.iter().any(|e| e.kind == BlockKind::from_u8(0xee)));
    for level in [Integrity::CrcOnly, Integrity::None] {
        let bytes = written(level);
        assert!(bytes != full, "{level:?}");
        let len = u64::try_from(bytes.len()).unwrap();
        let (sealed, out) =
            TapeWriter::seal_on(&bytes, (0, len), MemSink::<u64>::new(), None).unwrap();
        assert_eq!(sealed.was, level);
        assert!(out.tape().to_vec().unwrap() == full, "{level:?}");
    }
}
