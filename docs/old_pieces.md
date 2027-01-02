---
level: basic
---

# Deleting old pieces

A recorder that runs for weeks fills its disk unless old data goes. A [[chain]] makes that cheap: each [[piece]] is a
file of its own, and deleting the oldest one frees its space without rewriting anything. How does a [[reader]] tell
pieces deleted on purpose from pieces lost, and how are pieces removed while the chain is still written?

## Retention from the front

Retention by file deletes the oldest piece. Every piece left reads alone, and the chain reads as **head cut**: its
start was deleted, not damaged.

```rust
--8<-- "ww_tape_tests/tests/it/chains.rs:delete"
```

The drive's chain without piece 0 shows it. [`check_chain`] finds 3 pieces from piece 1, and both links between them
hold. The report says head cut, and so not whole. Piece 1 defines every track at its start, the carried ones.

A resume ([`PieceChain::resume_on`], or [`chain::resume`] for files) starts at the lowest piece there, as a reader
does. Retention and a writer that goes on after a restart thus work together.

A chain in memory keeps a bounded window the same way, in one of two shapes:

- A chain of memory pieces drops a closed piece with [`MemPieces::remove`]. A reader that already holds the piece
  reads on unchanged. The piece still being written is not removed ([`MemError::Unclosed`]).
- A chain in one memory tape drops its front with [`MemPieces::drop_front`]. The call frees the oldest pieces whole,
  in blocks of memory of up to 64 MiB, and offsets don't move. The tape then starts at its first kept piece
  ([`ByteSource::start`]). A reader opened on it finds the pieces from there as a head cut. The piece being written
  stays, and a read of a dropped piece fails with [`MemError::Dropped`].

## Pieces removed on purpose

An application may delete pieces from the middle of a chain on purpose, such as a stretch that a user cut out.
Without a note, the hole reads as pieces lost. The note is a list of the holes in a [[close]]. Each row names one hole,
however many pieces it holds, by its first and last [[piece number]], their ids and the last piece's [[content hash]]
([`RemovedHole`]).

<figure class="ww-figure" markdown="0">
--8<-- "docs/figures/removed.svg"
<figcaption>Two ways pieces go. Retention deletes the front and leaves no row, so the chain reads as head cut. A piece
removed from the middle gets a row in a later close, and the chain links over the hole by that row.</figcaption>
</figure>

The writer appends the note to the chain's last piece, after its close:

1. Resume the closed last piece ([`TapeWriter::resume_on`], or [`writer::resume`] for a file). An append would start
   a new piece, which cannot name removed pieces.
2. Name the removed pieces with [`TapeWriter::record_removed`], or whole holes with [`TapeWriter::record_holes`].
3. Close the piece. The new close names the pieces, and every later close of the piece names them again.

[`check_chain`] then links over the hole as [`ChainLink::Removed`] and checks both ends of the hole against the rows.
A row that disagrees with either end reads as broken. A chain whose first pieces were named this way reads as removed,
not as head cut. [The chain report](format.md#the-chain-report) gives the rules the writer enforces on the rows.

A resume walks over such a hole the same way. Any other hole stops it with [`ResumeError::Gap`], which names the
missing [[piece numbers|piece number]]. The writer never goes on after pieces that may have been lost.

## Removing pieces while the chain is written

[`PieceChain::remove`] removes closed pieces of a chain that is being written, in one call. The order of its steps
matters, since a crash can come between any two of them:

1. It names the removed pieces that come after a piece that stays, in the piece being written: one row for each run of
   them. It names again the holes that a removed piece named.
2. It closes that piece and syncs it, then writes on after the close ([`TapeWriter::close_and_go_on`]).
   It does so too where every piece before it goes and it holds only what its cut carried. A crash would take that, and
   no other piece holds it.
3. It takes the pieces out of the store, oldest first ([`PieceStore::remove`]): a file is deleted and its directory
   synced.

```rust
--8<-- "ww_tape_tests/tests/it/chain_removal.rs:remove"
```

A crash before the third step leaves pieces at hand that the rows name. A row for a piece still there plays no part in
a link. A crash part way through the third step leaves a hole that the rows cover. Either way the chain reads whole and
resumes:

```rust
--8<-- "ww_tape_tests/tests/it/chain_removal.rs:resume"
```

The pieces before every piece that stays get no row: they go as retention does, and the chain reads as head cut. Rows
for them would only pile up, while a head cut already says that the start was deleted. One case differs. An older
removed piece may still be in the store, such as one whose delete failed: the pieces after it then get rows too.

In a chain in one memory tape only those pieces go, as the tape's front ([`MemPieces::drop_front`]). A piece from the
middle of a tape is refused, as is the piece being written.

A chain written through a [`TapeMux`] removes pieces with [`TapeMux::remove`], once every unit sent before it is placed.
It has the calls of the next sections too.
[`TapeMux::with_store`] calls the store on the writing thread between units, such as to label the next piece file
([`FilePieces::set_next_label`]) before [`TapeMux::cut`].

### Removing pieces all the time {#removing-at-the-next-cut}

A recorder with a rule such as "keep the minute around each fault" removes pieces as long as it runs.
[`PieceChain::remove`] would close the piece being written each time and wait for the disk.
[`PieceChain::name_removed`] writes nothing: the close of the next cut holds the rows, and that close comes anyway.

```rust
--8<-- "ww_tape_tests/tests/it/holes.rs:name"
```

After the cut, [`PieceChain::take_deletable`] hands out the pieces to delete. Such a [`Deletable`] exists only once the
rows are on the disk, so nothing can be deleted too early. It may go to another thread, so that a slow delete doesn't
hold up the writing. The pieces are deleted oldest first, up to the first that fails:

```rust
--8<-- "ww_tape_tests/tests/it/holes.rs:delete"
```

Hand the result back with [`PieceChain::deleted`]. Until then the chain keeps the rows of those pieces apart from the
holes next to them. After a crash, the last piece of each row is what proves the pieces still there. A crash before the
cut leaves every piece in the chain, so name them again after the resume.

### How many holes a chain takes {#holes-max}

The rows follow the holes, not the pieces: 1,000,000 pieces removed around 1,000 kept ones take 1,000 rows. Holes that
touch become one, and holes before the oldest piece go with the head cut. A chain takes at most
[`REMOVED_HOLES_MAX`] (45,875) of them.

A removal that would make more is refused ([`RemovedRefusal::TooMany`]) before anything is written or deleted.
[`PieceChain::holes`] gives the holes at any time, so an application can warn long before. Removing kept pieces between
two holes, or the oldest pieces, makes room.

A piece's close names the holes made while it was written, and those that a piece removed then had named. Each later
close of the same piece names them all again. These are the bytes of one such close, its padding included:

```text
--8<-- "docs/generated/hole_rows.txt"
```

### Tracks that ended {#ended-tracks}

Each [[piece]] head holds a row of 96 bytes for every track that ever had data in the chain. Deleting old pieces alone
doesn't shorten it: the chain can't know that a track gets no more data. An application that makes new tracks for each
run says so with [`PieceChain::end_tracks`], or [`TapeMux::end_tracks`]:

```rust
--8<-- "ww_tape_tests/tests/it/ended_tracks.rs:end"
```

The next [[cut]] marks the rows. Once every piece with data of such a track is deleted, a later cut leaves its row out
and keeps only its number. A piece that is still there, or that doesn't read, keeps the row.

An ended track takes no more data ([`InputError::TrackEnded`]). Defined again after its row is gone, it is a new track
that starts at item 0. A crash before the next cut forgets the call, so make it again after the [[resume]].

For a chain that already has long heads, [`TapeWriter::tracks_undefined`] lists the tracks that the application's
definitions no longer hold. Choose the ended ones among them.

ww_tape up to 0.37 reads the data of a chain with ended tracks, but refuses to write on. Update every program that
writes the chain before the first call. [Ended tracks](format.md#ended-tracks) gives the exact rules.

### Tapes in a hole that are not proven {#unproven-tapes}

A resume may find a tape in a hole that nothing shows to be the piece removed. A copy put back from a backup is one.
The chain reads as if it were not there, and no removal deletes it. [`PieceChain::unproven`] names it with its place
and its size, and [`PieceChain::remove_unproven`] deletes it and says what it deleted. [`ChainReport::unproven`] lists
such pieces for a reader.

### Stale keys in older files {#pieces-with-stale-keys}

A chain that ww_tape 0.17.0 to 0.35.0 wrote may hold stale keys. After a crash and a [[cut]] the new
[[piece]] could carry an older value of a key, or a key deleted since. The newer record is still in the piece before.

The [[resume]] of a chain sees an older value there, and the next cut carries the newer one. It doesn't see a deleted
key that was carried as live. An application that needs the deletion deletes the key again.

[`ChainPieces::check_carries`] finds the stale keys of a chain at hand without writing to it, and the lookups by tick
after it answer with the newer records.

Resume and cut such a chain before its older pieces go: without them no reader can tell. [Carried records that may be
stale](format.md#stale-carried-records) says what the resume compares.

### Pieces closed without their carry {#pieces-without-carry}

After a crash right behind a cut, ww_tape up to 0.35.0 could close the new piece without the state and keys in force.
Only the pieces before it hold them, and a reader says so ([`KeysAt::not_carried`]).

[`PieceChain::remove`] mends such a piece first: it cuts to a new piece that carries the state and keys, and only then
deletes the older pieces. The next cut mends it too. Deleting the older piece files by hand loses the state: resume and
cut the chain before.

Where the definitions or keys of the older pieces don't read, no new carry can be put. The removal is then refused
([`RemovedRefusal::OnlyCopy`]) and removes nothing.

### When a piece file is not deleted

A store may refuse a delete. A piece file in a read-only directory stays, and so may a file that another program holds
open. The chain then writes on: it has named the pieces already, and a lingering file harms no reader. The removal
answers with the pieces it could not take out and the store's error ([`PiecesLeft`]). The pieces are no longer closed
pieces of the chain but pieces left ([`PieceChain::left`]).

```rust
--8<-- "ww_tape_tests/tests/it/pieces_left.rs:left"
```

Every later removal deletes the pieces left first, oldest first, and stops again at the first that fails. A removal of
no pieces does only that. A piece left may be named again, and no second row is written for it:

```rust
--8<-- "ww_tape_tests/tests/it/pieces_left.rs:retry"
```

A resume finds the pieces left in a hole that a row names, and walks over them as it would over the hole. The resumed
chain lists them as left, so the next removal deletes them. A piece left from before every piece that stays has no row, and a resume reads
it as a closed piece again. A chain in one file fails the same way at its front, since a file keeps every byte
([`FsError::Whole`]), and writes on. A [`TapeMux`] answers a removal the same way and writes on.
