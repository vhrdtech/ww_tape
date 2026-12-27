//! The code of the book's page "Tapes on another machine" (`docs/remote.md`).

use std::fs::File;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use exact_units::Bytes;
use ww_tape::TapeReader;
use ww_tape_remote::{
    BlockCache, ChangeMark, Generation, ListedFile, Listing, Reading, RemoteError, RemoteFolder,
    RemoteOptions, Transport, TransportError,
};

use super::{remove, same, scratch, tape};

/// The calls the page's transport makes to the other machine; here they read a folder of this one.
struct Connection {
    dir: PathBuf,
}

impl Connection {
    fn length(&self, name: &str) -> std::io::Result<u64> {
        Ok(std::fs::metadata(self.dir.join(name))?.len())
    }

    fn read(&self, name: &str, range: Range<u64>, out: &mut Vec<u8>) -> std::io::Result<()> {
        out.resize((range.end - range.start) as usize, 0);
        ww_tape_fs::positional::read_file_at(&File::open(self.dir.join(name))?, range.start, out)
    }
}

// --8<-- [start:transport]
/// One closed tape on another machine.
struct OneTape {
    connection: Connection,
}

impl Transport for OneTape {
    fn list(&self) -> Result<Listing, TransportError> {
        let len = self
            .connection
            .length("drive.wwt")
            .map_err(TransportError::link)?;
        Ok(Listing {
            files: vec![ListedFile {
                name: "drive.wwt".to_owned(),
                generation: Generation::new("first"),
                len,
                closed: true,
            }],
            mark: ChangeMark(1),
        })
    }

    fn changed(&self, _: ChangeMark, wait: Duration) -> Result<Option<Listing>, TransportError> {
        // a closed tape never changes
        std::thread::sleep(wait);
        Ok(None)
    }

    fn fetch(
        &self,
        name: &str,
        _: &Generation,
        range: Range<u64>,
        out: &mut Vec<u8>,
    ) -> Result<(), TransportError> {
        self.connection
            .read(name, range, out)
            .map_err(TransportError::link)
    }
}
// --8<-- [end:transport]

#[test]
fn the_page_reads_a_tape_of_another_machine() {
    let bytes = tape();
    let home = scratch("remote_book_home");
    std::fs::write(home.join("drive.wwt"), bytes).unwrap();
    let cache_dir = scratch("remote_book_cache");
    let transport = OneTape {
        connection: Connection { dir: home.clone() },
    };
    // --8<-- [start:open]
    let cache = BlockCache::open(&cache_dir, Bytes::new(10 << 30)).unwrap();
    let folder = RemoteFolder::open(transport, &cache, RemoteOptions::default()).unwrap();

    // on a thread that may wait: at most a minute for each read
    let waiting = Reading::Wait(Duration::from_secs(60));
    let file = folder.file("drive.wwt", waiting).unwrap();
    let reader = TapeReader::open(file.clone()).unwrap();
    // --8<-- [end:open]
    reader.verify(0).unwrap();

    // --8<-- [start:present]
    // on the thread that draws: what is here, or an answer at once
    let lane = folder.view();
    let drawn = file.reading(Reading::Present(lane));
    let mut head = [0; 4096];
    let picture = match ww_tape::ByteSource::read_at(&drawn, 0, &mut head) {
        Ok(()) => "the tape",
        // the bytes are on their way
        Err(RemoteError::NotHere { .. }) => "a placeholder",
        Err(error) => panic!("{error}"),
    };
    // --8<-- [end:present]
    assert_eq!(picture, "the tape");
    same(&head, &bytes[..head.len()], "the head, which verify read");
    std::fs::remove_dir_all(home).unwrap();
    remove(&cache_dir);
}
