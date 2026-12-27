---
level: basic
---

# Reading a tape

A recording can run to gigabytes, 3.6 GB for a minute of a radio capture. The question asked of it is often about one
second. A [[reader]]
answers it with a few small reads. It opens a file or a [[chain]], finds the [[blocks]] of one [[track]] in a time
range, and looks up the [[state]] in force there. Each step uses what a closed [[piece]] says about itself at its end
and in its index.

The example is a query on the drive's recording for the second around the fault at minute 52 of its hour. The recording
is a chain of four [[pieces]], about 114 MB in all. Every number below comes from [`src/fault.rs`]. This program
runs each step on that recording and counts the bytes it reads. `cargo run -p example_drive` prints them.

??? example "What `cargo run -p example_drive` prints for the query"

    ```console
    $ cargo run -p example_drive
    ```

    ```text
    --8<-- "docs/generated/fault.txt"
    ```

??? example "What the same program prints for the paged steps"

    ```text
    --8<-- "docs/generated/paged.txt"
    ```

## Byte sources

A [[reader]], [`TapeReader`], reads a [[tape]] through a [[byte source]]: anything with a length that reads bytes at an
offset. The trait is [`ByteSource`], and the crate provides it for these:

- a byte slice or a `Vec<u8>`, such as a whole file read into memory;
- a file on disk, through [`FileSource::open`], which reads only what the reader asks for;
- a tape still being written into memory, through [`MemSink::tape`].

An HTTP resource read by range requests can be a byte source too. The reader itself needs no file system and no threads,
so it builds for WebAssembly and runs in a browser or a tool. It needs an allocator, like the writer, and it is not
meant for firmware. A small device reads its own log with [logring](related_books.md#logring-a-log-store-on-the-device).

In the example, the drive's four pieces lie back to back in one file. The program wraps that file in a byte source
that counts each read, and so measures what each step costs.

## Opening from the tails

A [[closed]] [[piece]] describes itself at its end. Its last 164 bytes are the [[tail]], which gives the piece's length
and the offset of its [[close record|close]]. [`TapeReader::open`] therefore starts at the end of the bytes and works
backwards:

1. It reads the tail of the last piece, and from it the piece's start.
2. It reads that piece's close, which lists every track the piece holds with its items and ticks, and its
   [[piece head]].
3. The tail of the piece before lies just before that start, so the reader steps back piece by piece.

<figure class="ww-figure" markdown="0">
--8<-- "docs/figures/seek.svg"
<figcaption>Above, a closed piece: the reader reads the tail (1), the close (2), the final index's directory (3) and
one list's page rows (4), then (5) one page of entries and only the blocks it names. Below, an unclosed piece: the newest checkpoint and its back
pointers list every earlier block, and the reader scans the blocks after it.</figcaption>
</figure>

For the drive's chain, opening reads about 11 KB in 12 reads, and [`TapeReader::pieces`] lists four pieces. Each
[`PieceInfo`] holds the piece's start and end and its close with a row per track. A close names its piece, so the
piece's head waits until a read needs it ([`TapeReader::head`]). The row of `phase_a` says which ticks the track's
[[chunks]] cover in that piece. The program picks the piece whose row reaches 52:00, without another read:

```rust
--8<-- "examples/example_drive/src/fault.rs:open"
```

??? example "What the example uses here: `fault_at`, `key`, `Opened`"

    ```rust
    --8<-- "examples/example_drive/src/fault.rs:fault_at_item"

    --8<-- "examples/example_drive/src/defs.rs:key_item"

    --8<-- "examples/example_drive/src/fault.rs:opened_item"
    ```

The fault lies in piece 3, the last one. A piece that a crash left without a tail is found from its newest
[[checkpoint]] instead, as [When the power fails](crashes.md#how-a-reader-finds-the-end) shows. A piece still being
written, or closed more than once, reads as [Reading a growing piece](growing_pieces.md) explains. A [[raw medium]] such
as a card is read forwards from its start, since an older recording's tail there may pass for the newest one. Open it
with [`TapeReader::open_with`] and [`Medium::Raw`]; [Where the data ends on a raw card](raw_media.md) explains why.

## Finding blocks through the index

The [[final index]] of a closed piece lists every [[block]] with an [[index entry]]. An entry says where the block is
and what it holds, so a reader picks blocks before it reads any:

| Field of [`IndexEntry`] | What it says |
|---|---|
| `offset`, `len` | where the block lies in the piece |
| `kind`, `track_id` | a records block, a chunk or a summary block, and of which track |
| `first_item`, `count` | the [[item numbers]] the block holds |
| `first_tick`, `last_tick`, `latest_end` | the ticks of its first and last item, and the latest end of any item |

### A track's whole list

[`TapeReader::track_entries`] gives every entry of one track in file order. In a closed piece it reads the final
index's head and that track's entries, each checked by its own CRC. It never walks the file. The example asks for
`phase_a` in the second either side of the fault:

```rust
--8<-- "examples/example_drive/src/fault.rs:find"
```

??? example "What the example uses here: `fault_at`, `key`, `Found`"

    ```rust
    --8<-- "examples/example_drive/src/fault.rs:fault_at_item"

    --8<-- "examples/example_drive/src/defs.rs:key_item"

    --8<-- "examples/example_drive/src/fault.rs:found_item"
    ```

`phase_a`'s entries in the last piece number 1 637, its chunks and its summary blocks. The query keeps two of them,
the chunks from 51:59.000 to 51:59.999 and from 52:00.000 to 52:00.999. It reads about 198 KB in 4 reads, almost all
of them the track's entries. A track with a chunk every second has a long list. [The next chapter](index_pages.md) reads
only the part of it that a query needs.

<figure class="ww-figure" markdown="0">
--8<-- "docs/plots/index_select.svg"
<figcaption>The index entries of <code>phase_a</code> and <code>can0</code> in the drive's last piece, each over
the ticks it covers, and the entries a query for the stretch around the fault reads. Drawn by
<code>ww_tape_figures</code> from the drive's recording at 1/1000 of its data, where a chunk covers a minute instead of
a second.</figcaption>
</figure>

## State at a place

Data often needs a state to mean something. The items of a [[state track]] stay in force until the next one replaces
them. A tape therefore has no "current state" of a whole file: what is in force depends on the place. A reader asks
for the state in force where its data starts. The two chunks of the example give the drive's current, for instance,
and the `mode` track says what the controller was doing.

[`TapeReader::state_at`] finds the newest record of a [[slot]] whose block starts before a place. Every state record
has an index entry of its own, which holds its slot and the hash of its item. The lookup therefore goes through the
index to the one block it needs:

```rust
--8<-- "examples/example_drive/src/fault.rs:mode"
```

??? example "What the example uses here: `number_of`, `InForce`"

    ```rust
    --8<-- "examples/example_drive/src/fault.rs:number_of_item"

    --8<-- "examples/example_drive/src/fault.rs:in_force_item"
    ```

At the chunk before the fault, the mode is `run, 31 A limit`, and its record from 45:36 lies about 12 MB behind. That
record is the [[state copy]] which the [[writer]] adds after the record the cut carried into the last [[piece]]. At the
chunk from 52:00, the mode is `fault: overcurrent`, from 52:00, and lies about 2 KB behind.

The number of `mode` is only the file's name for the track, so the reader first finds it by its key among the
definitions in force. With that, both lookups together read about 5.3 KB in 8 reads. Neither reads the final
index's head: the reader kept it from the query before. Each record lies within [[near]],
32 MiB, so a reader of the last piece alone finds both.

[`TapeReader::definitions_at`] answers the same question for every [[definition]] at once: the clocks, the clock map
and each track's definition in force at a place. The program uses it to learn `phase_a`'s period before it reads the
samples. [`TapeReader::item_by_hash`] finds a state item by the hash of its bytes, for an application that refers to
an item that way.

### State at a tick

A viewer has a time axis, not a file offset. [`TapeReader::state_at_tick`] finds the record of a slot in force at a tick:
the record of the largest tick at most that one. The final index lists the puts of each state track in lists of their
own, and the definitions in one more. [`TapeReader::state_pages`] gives the pages of one state track, and
[`TapeReader::definition_pages`] those of the definitions, which an open reads. Each row states the smallest and
largest tick of its puts:

```rust
--8<-- "examples/example_drive/src/paged.rs:state_at_tick"
```

The lookup reads the pages whose rows reach the tick, the newest first, and stops when no page left can hold a newer
record. At the fault it finds `fault: overcurrent` from 52:00.000, reading about 895 bytes in 3 reads, since the `mode`
track has one page of puts. A track of many puts has many pages, and the lookup still reads only the few near the tick.
[`TapeReader::state_entries_in`] lists the puts of a track in a range of ticks, again from the pages that reach it:

```rust
--8<-- "examples/example_drive/src/paged.rs:state_entries_in"
```

The five minutes before the fault hold one put to `mode`, found by reading about 832 bytes in 2 reads.

### When a lookup meets damage

Damage is a reason to look further back, never an error. When the newest record of a slot does not read, the lookup
lists it as lost and takes the next older record. It also names the stretches the index does not cover, because a
newer record may lie there. Such a stretch is a [[gap]] a scan read past, the bytes after a [[torn end]], or what a
damaged index block left unread.

<figure class="ww-figure" markdown="0">
--8<-- "docs/figures/state_lookup.svg"
<figcaption>A state lookup walks back from its place through the slot's index entries. It passes a record whose block
is damaged, notes a stretch the index does not cover, and takes the next record that reads. The answer names
both.</figcaption>
</figure>

A [`Lookup`] carries the record, the lost blocks, the uncovered stretches and whether its read budget ran out.
[`Lookup::is_whole`] says that none of these happened, so no newer record can hide. Both lookups of the example are
whole. A lookup by tick names the uncovered stretches of the whole piece, since a record there may be newer by tick
wherever it lies. A viewer that shows a state from a lookup that is not whole marks it as uncertain.

## Reading the items of a block

Once the reader has an entry, [`TapeReader::read_block`] reads the block and checks its [[CRC-32C]].
[`TapeReader::read_chunk_head`] reads only a chunk's head, up to its payload, which gives a [[series chunk]]'s
[[grid]] without its samples. What comes next depends on the kind of block:

| Block | Read with | Chapter |
|---|---|---|
| a [[records block]] | [`Block::records`]: each record's track, time and item | [Blocks](blocks.md) |
| an [[events chunk]] | its time columns and payloads, in place | [Events](events.md) |
| a [[series chunk]] | its samples, from any sample on | [Series](series.md) |
| a [[summary block|summary]] | its nodes, a coarse view of a track | [Summaries](summaries.md) |

A block that fails its CRC is damaged, and a reader skips it. Its index entry still says what it held: which track,
which items and which ticks. [When bytes go bad](damage.md) shows how much of a damaged chunk still reads.

## Reading items where they lie

A decoder of video or audio takes a packet at a time, and a read into a buffer copies every packet once more. A
mapped file avoids that copy. [`MappedTape`] maps a file into memory and hands out an item's [[payload]] as a slice of
the mapping. A hold beside the slice keeps the mapping alive, so a decoder may keep the packet past the call:

```rust
--8<-- "ww_tape_tests/tests/it/mapped.rs:mapped"
```

The checks stay, at a lower cost. An item read checks the [[segments|segment]] its payload lies in against their
CRCs, and the tape keeps each answer. A seek into a large chunk thus checks one segment, and a second read of it checks
none. A segment that fails is refused by its file, its chunk and its number, every time it is asked for.

Only bytes that no writer takes back are mapped. A [[resume]] after a crash cuts the torn end of the last piece. The
mapping therefore stops at the last block the index or a scan lists. Mapped reads work on Unix and on Windows.

Windows refuses to cut a mapped file. A resume there goes on after the torn end if the file's [[layout]] allows gaps
([Beyond a torn block](resume_cases.md#a-file-that-cannot-be-cut)). Otherwise it waits until no reader maps the file.

[`MappedTape::refresh`] looks at a growing file again and finds the chunks written since. It refuses a file that was
cut, replaced or rewritten, such as by a seal. A mapping of such a file would read bytes that are gone or changed. After
a seal, [`MappedTape::open`] maps the sealed file again, while the old mapping lives on in its holds.
[Mapped reads](format.md#mapped-reads) lists what a refresh compares.

A file of another machine is mapped as its local cache fills ([Items in place](remote.md#items-in-place)).

The next chapter reads a track's index a page at a time. The one after reads an events chunk in place, such as the
frames on `can0` around the fault.
