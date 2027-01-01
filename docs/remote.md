---
level: advanced
---

# Tapes on another machine

A recorder often runs on one machine while the person who looks at the recording sits at another. A [[reader]] needs
only a few parts of a long [[tape]] to draw it, so copying the whole file first wastes time and disk space. The crate
`ww_tape_remote` fetches the parts a reader asks for and keeps them on the local disk. A second look then costs no
network traffic.

The machine that holds the files is called the home on this page.

## What the application brings

The crate knows no network. An application implements the trait [`ww_tape_remote::Transport`] over the connection it
already has. Three calls are enough, and a fourth one saves round trips:

- `list` gives the files at the home, each with its name, its final length, and whether it is closed.
- `changed` waits until that list differs from the one seen last.
- `fetch` brings a range of bytes of one file.
- `fetch_ranges` brings many ranges of one file in one request ([below](#places-known-from-an-index)).

This transport reads one closed tape through a connection:

```rust
--8<-- "ww_tape_tests/tests/it/remote/book.rs:transport"
```

Each file also carries a [`ww_tape_remote::Generation`], a token that the home chooses. It stays the same while the file
only grows. A home that rewrites a file under the same name gives it another generation, so old and new bytes never mix.

## Opening a tape

A [`BlockCache`] is a directory on the local disk with a limit in bytes. A [`RemoteFolder`] joins it with the transport,
and [`RemoteFolder::file`] gives a file that a [`TapeReader`] opens like any other source:

```rust
--8<-- "ww_tape_tests/tests/it/remote/book.rs:open"
```

The file reads with [`Reading::Wait`] here. A read of bytes that are not local fetches them and waits, up to the time
given. When that time passes, the error is `RemoteError::Late`, which also says whether the link is down. While the
link is down, the crate keeps trying by itself.

## Drawing without waiting

A thread that draws a window must not wait for a network. It reads with [`Reading::Present`], which looks in memory
and on the local disk only. When bytes are missing, the read gives `RemoteError::NotHere` at once and asks for them in
the background:

```rust
--8<-- "ww_tape_tests/tests/it/remote/book.rs:present"
```

The callback `RemoteOptions::on_news` tells when bytes arrive, so that the window draws again.

Each request belongs to a [`View`], such as one lane of a window. The newest request of a view goes first. When the
lane scrolls on, [`View::renew`] drops its older requests, and the crate no longer fetches what nobody looks at.

[`RemoteFolder::stats`] says for a progress line how many bytes came (`fetched`) and how many are asked for and have not
come yet (`awaited`). The second number is what is asked for now, not all that is left: a reader often asks for more once
these bytes are here.

## Places known from an index

The crate fetches parts of 256 KiB, which suits a reader that goes through a file in order. An index often names a
few short blocks far apart instead, and a whole part for each of them is mostly bytes that nobody reads.
[`RemoteFile::ask_ranges`] takes those places before the reads. It fetches exactly these bytes, and the reads that
follow wait for them or give `NotHere`, without asking for a whole part. [`RemoteFile::is_here`] says whether bytes are
on this machine and asks for nothing, for a reader that can draw a coarser answer meanwhile.

A transport that can put many ranges in one request says how many with `ranges_max` and brings them with
`fetch_ranges`. The number is asked before each request, so an application can wait until the home says which version
it is. Without these two methods every request holds one range. The crate then joins ranges that lie in the same part
or in neighbouring parts, so it makes no more requests than for whole parts.

The home must check a request before it reads. [`ww_tape_remote::check_ranges`] refuses:

- more than 1024 ranges, or more than 4 MiB in one answer
- an empty range, ranges out of order and ranges that overlap
- a range past the final length of the file

The crate checks the answer too: the number of ranges and the length of each. A wrong answer counts as an error of the
link, and none of its bytes is kept.

## What is on the disk

The crate fetches and keeps a file in parts of 256 KiB. Beside the bytes it keeps a [[BLAKE3]] hash of each part. A
part counts as local only when its bytes match that hash.

Exact ranges lie in the same file at their own places, each with a hash of its own in a second side file. They never
make a part count as local. A program with an older version of the crate, which knows no ranges, fetches the whole
part there.

This rule covers a crash. The bytes go to the disk before their hash, and a crash may lose either one. The hash then
does not match, and the crate fetches the part again. A gap in the file never reads as zeros.

The directory stays under its limit. When a new part does not fit, the file used longest ago goes first. An open file
never goes. When open files fill the whole limit, new parts stay in memory, up to 32 MiB.

Two programs may share one directory. When both open the same file, one of them keeps new parts, and the other reads
what is there.

## When the other machine is not reached

The cache also keeps the list of files that the home gave last. An application may therefore start while the network
is down, and every part that a reader saw before still reads. A file opens at the length up to which it was read
here. [`RemoteFolder::link_error`] says why the home is not reached.

The crate keeps asking for the list. When the home answers, the files grow to their new length by themselves.

## A file that grows

A file at the home may still grow. The crate fetches the new bytes first and shows the new length afterwards. A reader
that opens the source again after a change therefore finds every new byte on the local disk.
[`RemoteFile::wait_status`] waits for such a change.

[`RemoteFile::status`] also tells when the home replaced or removed the file. The open file still reads the parts that
are local, and opening the name again gives the new file. [Reading a growing piece](growing_pieces.md) explains what a
reader sees of a [[piece]] that is not closed yet.

### Following it

A [`ChainFollower`] hands out each [[block]] of a growing [[chain]] once. It reads a chain at the home through a
[`RemoteChain`]. That names the directory with the piece files, or the one file that holds them all:

```rust
--8<-- "ww_tape_tests/tests/it/remote/book.rs:follow"
```

With `Reading::Present` the follower hands out the first blocks while later ones are still on their way. With
`Reading::Wait` a look waits for about 1 MiB, or for the end of the file, before it hands out a block. An async task should follow with
`Reading::Present`, since a read that waits holds its thread.

A home may list a file as new bytes after a crash and a [[resume]], or after a seal. The follower then looks for
three blocks it read: the last one, the newest one with data, and the piece's head. When the new file holds them at the
same places, the follower goes on after the last one. A seal writes the blocks with hashes again, so the follower
accepts those with new checks. Otherwise it gives `FollowError::Replaced` once, and a new follower reads the new file
from its start.

## Items in place

A [`MappedTape`] hands out items as slices of a mapped file. Over a remote file it maps the local file that the cache
fills:

```rust
--8<-- "ww_tape_tests/tests/it/remote/book.rs:map"
```

Each read first asks for the parts it needs, then touches the memory. A missing part gives `RemoteError::NotHere`, or
is waited for, as the file's `Reading` says. It never counts as damage, so the same item reads once its bytes are
here. When the cache has no room for a part, the item is a copy instead of a slice.

An item holds its file open in the cache, so the cache can't remove the file before the item is dropped.
