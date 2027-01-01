//! A follower over files whose bytes come late: what it hands out is what a follower of the same files on this
//! machine does.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::rc::Rc;
use std::time::Duration;

use ww_tape::{Integrity, PieceTapes};
use ww_tape_fs::follow::{
    ChainFiles, ChainFollower, Ended, FollowError, FollowOptions, FollowStart, FollowWake,
    FollowedFile, LocalChain,
};
use ww_tape_fs::piece_name;
use ww_tape_mux::MuxOptions;

use crate::follow::{OWNER, define, options, send};
use crate::pieces::scratch;

/// A chain of this machine whose every read fails the first time, as one of bytes on their way does. A file opened
/// anew has none of its bytes, as one a cache keeps nothing of.
struct Late {
    files: LocalChain,
    /// Raised, it replaces the files open now.
    generation: Rc<Cell<u32>>,
}

struct LateFile {
    file: std::fs::File,
    /// The offset of each read refused.
    refused: RefCell<BTreeSet<u64>>,
    opened_at: u32,
    generation: Rc<Cell<u32>>,
}

impl ChainFiles for Late {
    type File = LateFile;
    type Wake = FollowWake;

    fn tapes(&self) -> PieceTapes {
        self.files.tapes()
    }

    fn pieces(&self) -> io::Result<Vec<u64>> {
        self.files.pieces()
    }

    fn open(&mut self, piece: u64) -> io::Result<LateFile> {
        Ok(LateFile {
            file: self.files.open(piece)?,
            refused: RefCell::default(),
            opened_at: self.generation.get(),
            generation: self.generation.clone(),
        })
    }

    fn wake(&self) -> FollowWake {
        self.files.wake()
    }
}

impl FollowedFile for LateFile {
    fn read_some(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if self.refused.borrow_mut().insert(offset) {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.file.read_some(offset, buf)
    }

    fn is_replaced(&self) -> bool {
        self.opened_at != self.generation.get()
    }
}

/// Every read that says its bytes are on their way is made again and gives them: no block is lost, twice or out of
/// order, those held back until a later one checked included. A file replaced by the same bytes is checked and gives
/// none again.
#[test]
fn bytes_that_come_late_lose_no_block() {
    let dir = scratch("follow-late");
    let mux =
        ww_tape_fs::mux::create(&dir, OWNER, 0, &[], options(4), MuxOptions::default()).unwrap();
    let senders = define(&mux);
    for k in 0..6 {
        for (t, s) in senders.iter().enumerate() {
            send(s, t as u64, k);
        }
    }
    drop(senders);
    mux.close().unwrap();
    let mut want = Vec::new();
    let mut here = ChainFollower::new(&dir, FollowOptions::default()).unwrap();
    while let Some(f) = here.try_next().unwrap() {
        want.push((f.piece, f.offset, f.block.bytes().to_vec()));
    }
    assert!(here.is_closed());

    let files = Late {
        files: LocalChain::new(&dir, PieceTapes::Each),
        generation: Rc::default(),
    };
    let generation = files.generation.clone();
    let mut late = ChainFollower::over(files, FollowStart::First, Duration::ZERO).unwrap();
    let (mut got, mut refused) = (Vec::new(), 0);
    loop {
        match late.try_next() {
            Ok(Some(f)) => got.push((f.piece, f.offset, f.block.bytes().to_vec())),
            Ok(None) => break,
            Err(FollowError::Io(e)) if e.kind() == ErrorKind::WouldBlock => refused += 1,
            Err(e) => panic!("{e}"),
        }
    }
    assert!(late.is_closed(), "read to the last piece's close");
    assert!(refused > 5, "{refused} reads refused");
    assert_eq!(got.len(), want.len());
    assert!(got == want, "the same blocks in the same order");

    generation.set(1);
    let mut refused = 0;
    loop {
        match late.try_next() {
            Ok(None) => break,
            Err(FollowError::Io(e)) if e.kind() == ErrorKind::WouldBlock => refused += 1,
            other => panic!("{other:?}"),
        }
        assert!(refused < 10, "a read refused once is made on the same file");
    }
    assert!(refused > 0, "the new file was looked at");
    assert!(late.is_closed());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// What a follower holds back is read again once the block after it checks. A seal before that writes the same blocks
/// with other checks, and each is still handed out. In a file cut before that, the follower says once that what it read
/// is gone.
#[test]
fn a_block_held_back_is_known_again_by_what_it_is() {
    let (_, pieces) = crate::range_hash::write_at(PieceTapes::Each, 0x3a9, Integrity::None);
    let dir = scratch("follow-held");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(piece_name(pieces.len() as u64 - 1));
    let fresh = || {
        std::fs::write(&path, pieces.last().unwrap()).unwrap();
        ChainFollower::new(&dir, FollowOptions::default()).unwrap()
    };
    let rest = |mut f: ChainFollower| {
        let mut offsets = Vec::new();
        while let Some(b) = f.try_next().unwrap() {
            offsets.push(b.offset);
        }
        offsets
    };
    let want = rest(fresh());

    let mut f = fresh();
    assert_eq!(f.try_next().unwrap().unwrap().offset, want[0]);
    ww_tape_fs::writer::seal(&path, None).unwrap();
    assert!(std::fs::read(&path).unwrap() != *pieces.last().unwrap());
    assert_eq!(rest(f), want[1..], "after the seal");

    let mut f = fresh();
    f.try_next().unwrap().unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(0).unwrap();
    let error = loop {
        match f.try_next() {
            Ok(b) => assert!(b.is_some(), "it held blocks back"),
            Err(e) => break e,
        }
    };
    assert!(matches!(error, FollowError::Replaced { .. }), "{error}");
    assert!(f.try_next().unwrap().is_none(), "told once");
    assert!(matches!(f.ended(), Some(Ended::Replaced { .. })));
    std::fs::remove_dir_all(&dir).unwrap();
}
