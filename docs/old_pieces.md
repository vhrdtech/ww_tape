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
Without a note, the hole reads as pieces lost. The note is a list of the removed pieces in a [[close]]. Each row gives
one removed piece's [[piece number]], id and [[content hash]] ([`RemovedPiece`]).

<figure class="ww-figure" markdown="0">
--8<-- "docs/figures/removed.svg"
<figcaption>Two ways pieces go. Retention deletes the front and leaves no row, so the chain reads as head cut. A piece
removed from the middle gets a row in a later close, and the chain links over the hole by that row.</figcaption>
</figure>

The writer appends the note to the chain's last piece, after its close:

1. Resume the closed last piece ([`TapeWriter::resume_on`], or [`writer::resume`] for a file). An append would start
   a new piece, which cannot name removed pieces.
2. Name the removed pieces with [`TapeWriter::record_removed`].
3. Close the piece. The new close names the pieces, and every later close of the piece names them again.

[`check_chain`] then links over the hole as [`ChainLink::Removed`] and checks both ends of the hole against the rows.
A row that disagrees with either end reads as broken. A chain whose first pieces were named this way reads as removed,
not as head cut. [The chain report](format.md#the-chain-report) gives the rules the writer enforces on the rows.

A resume walks over such a hole the same way. Any other hole stops it with [`ResumeError::Gap`], which names the
missing [[piece numbers|piece number]]. The writer never goes on after pieces that may have been lost.

## Removing pieces while the chain is written

[`PieceChain::remove`] removes closed pieces of a chain that is being written, in one call. The order of its steps
matters, since a crash can come between any two of them:

1. It names each removed piece that comes after a piece that stays, in the piece being written. It names again the
   rows that a removed piece held for a hole removed before.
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
for them would only pile up, while a head cut already says that the start was deleted. In a chain in one memory tape
only those pieces go, as the tape's front ([`MemPieces::drop_front`]). A piece from the middle of a tape is refused, as
is the piece being written.

A chain written through a [`TapeMux`] removes pieces with [`TapeMux::remove`], once every unit sent before it is placed.
[`TapeMux::with_store`] calls the store on the writing thread between units, such as to label the next piece file
([`FilePieces::set_next_label`]) before [`TapeMux::cut`].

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

A resume finds a piece left that a row names, and walks over it as it would over the hole. The resumed chain lists it
as left, so the next removal deletes it. A piece left from before every piece that stays has no row, and a resume reads
it as a closed piece again. A chain in one file fails the same way at its front, since a file keeps every byte
([`FsError::Whole`]), and writes on. A [`TapeMux`] answers a removal the same way and writes on.
