---
level: advanced
---

# Reading a growing piece

A piece is not always finished when a reader opens it. A writer may still write it, or may have closed it and opened
it again to write on. A recorder that closes its file every minute is such a writer, and a viewer may open the file in
between. The viewer should read every closed minute and the whole blocks of the minute being written.

## The close in force

A writer may close a piece, open it again later and write on after the close. Each such session ends with a close
record and a tail of its own, so one piece can hold several closes ([Closing more than
once](format.md#closing-more-than-once)). The stretch after a close starts with an append head.

The reader takes the last close whose tail is whole and follows it directly: the [[close in force]]. Bytes after it
form an [[unclosed tail]]: a writer still writing, or one that a crash stopped. The reader lists their whole blocks as
it lists those of an unclosed piece, and never reports them as damage.

<figure class="ww-figure" markdown="0">
--8<-- "docs/figures/growing_piece.svg"
<figcaption>A piece closed twice and written on again. The second close is the close in force, and the blocks after
its tail form the unclosed tail, which grows while the writer writes.</figcaption>
</figure>

The reader tells where each part lies:

- `PieceInfo::close` holds the close in force, and [`TapeReader::closes`] lists it with every close before it,
  oldest first.
- [`PieceInfo::closed_end`] gives the offset where the close in force ends, at the end of its tail.
- [`PieceInfo::is_closed`] is true when nothing follows that tail.
- [`TapeReader::unclosed`] gives the range of the unclosed tail.
- [`TapeReader::closed_entries`] gives the index entries that the close in force covers.
- [`TapeReader::close_summary`] reads the summary block that the close in force names, when it names one.

A test closes a piece once and writes three more blocks after it. The reader then sees one close and an unclosed tail
from the close's end to the end of the bytes:

```rust
--8<-- "ww_tape_tests/tests/it/reclose.rs:close_in_force"
```

## Noticing that a tape grew

A reader sees the bytes that its source held when it opened. A writer that appends later changes nothing the reader
holds, so the reader goes on reading a consistent prefix.

To notice growth, compare the size of the source with the length the reader opened. When the size is larger, open
the source again to read the new bytes:

```rust
--8<-- "ww_tape_tests/tests/it/reclose.rs:growth"
```

## Checking each close

[`TapeReader::verify`] checks each stretch of the piece against the close that ends it, oldest first. The result says
whether every check held, and which bytes no close covers yet:

```rust
--8<-- "ww_tape_tests/tests/it/reclose.rs:verify"
```

Once the writer closes the piece again, the same check covers two stretches and leaves no byte unchecked.

## Following a chain while it is written

A reader in another process than the writer follows a [[chain]] with [`ChainFollower`]. It hands out each [[block]]
once the block checks, and remembers where the valid prefix of the [[piece]] ends. When the file grows, it reads on
from there. A block the writer is still writing, or a [[torn end]] that a crash left, is read again at the next look.
So a block is never handed out half.

A writer that resumes after a crash cuts back the torn end and writes on in the same piece. It also cuts back blocks
that wait for the next block: puts that belong with it, and a piece's end before its tail. The follower holds such
blocks back until the block they wait for checks. It never hands out a block that a resume took back. At the tail of
a piece whose [[close]] names the next piece, it moves on to that piece's file.

The follower waits for a change of the chain's files: inotify on Linux, else it looks again after a poll interval. A
thread that shares the follower with others, behind a lock, must not hold it while it waits. It waits on a handle
from [`ChainFollower::wake`] instead, a watch of its own, and takes the lock only to read on. A write made after the
handle was made ends its next wait at once. So no write is missed between a look that found nothing and the wait.

### When a read fails

No error makes the follower skip a block in silence. After a read that failed, the next call makes the same read
again. A caller that goes on gets every block once and in order.

An error about one block, such as definitions that don't hold together, is told once. The next call hands out what
follows. A piece can also be removed while the follower is in it. The follower says so once
(`FollowError::Removed`), and goes on at the oldest piece still there.

Two errors end the chain for this follower. `FollowError::Replaced` says that the file no longer holds what was read
of it. `FollowError::RunTooLong` says that damage left a run of blocks longer than any writer makes. The follower
tells such an error once, after the blocks before it. Each later call returns nothing, and `ChainFollower::ended`
keeps the reason.

A file renamed over the one that is followed doesn't show in the open file, so the follower reads on in the old one.
An application that expects such a rename compares the file at the path itself.

A chain on another machine is followed the same way
([Following it](remote.md#following-it)).

### Starting after a checkpoint

A follower that starts at a piece's first block reads the whole piece once, however long it is. A reader that has
read the piece's index already knows what lies before the newest [[checkpoint]]. [`FollowFrom::checkpoint`] takes the
place right after that checkpoint from such a reader, with the definitions in force there, and
[`ChainFollower::from_checkpoint`] starts the follower there. It reads only the blocks after the checkpoint, so its
start costs what the piece's last stretch costs. A piece found without a checkpoint gives no such place, and the
follower starts at the first block.

The place also names the blocks the reader saw there. The follower's first call checks that the file still holds them,
and gives `FollowError::Replaced` if another recording has taken the path.

Three pieces build on the follower:

- [`TrackFollower`] gives the items of one [[track]], decoded as their [[chunks|chunk]] land, and reports a jump in
  item numbers as lost items.
- [`TimeMerge`] merges several chains, one per capture process, by time. An item comes out once every chain has shown
  that it holds nothing older, so the merge waits for the slowest chain. A chain that stays quiet longer than a set
  wait is left out, and its older items come out marked late.
- [`TapeMux::watch`] wakes a reader in the writer's own process each time the writing thread places more, with no
  polling.
