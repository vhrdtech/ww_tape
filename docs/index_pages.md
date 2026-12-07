---
level: basic
---

# Reading a track a page at a time

A track of an hour has thousands of index entries, and a query needs a few of them. The [[final index]] of a closed
piece therefore cuts a track's entries into lists and pages, and states what each holds. A [[reader]] then reads the
part of the index that a query reaches and skips the rest.

The example is the query of [Reading a tape](reading.md): `phase_a` in the last piece of the drive's recording, in the
second around the fault. Every number below comes from [`src/paged.rs`], which runs each step and counts the bytes it
reads. `cargo run -p example_drive` prints them.

??? example "What the program prints for the paged steps"

    ```console
    $ cargo run -p example_drive
    ```

    ```text
    --8<-- "docs/generated/paged.txt"
    ```

## Lists by kind, tree and level

A final index does not keep a track's entries in one run. It cuts them into [[lists|index list]], one for each block
kind, summary tree and level of the track's [[summary]]. A reader that wants one level of a tree reads that list alone.
[`TapeReader::track_pages`] says which lists a track has without reading an entry:

```rust
--8<-- "examples/example_drive/src/paged.rs:track_pages"
```

In the last piece, `phase_a` has six lists. Its 900 chunks are one, and the five levels of its summary tree are the
others, with 688, 44, 3, 1 and 1 entries. Listing the pages reads about 3.4 KB in 1 read, the page rows. The reader
kept the final index's head from the steps before. A viewer that draws the whole hour from the summaries needs one
level, and [`TapeReader::list_entries`] reads that level's list in every piece:

```rust
--8<-- "examples/example_drive/src/paged.rs:level"
```

The overview of [Summaries](summaries.md) takes level 1. Its 175 blocks in the four pieces take about 35 KB in
8 reads from their own lists. The whole lists of the same four pieces take about 794 KB in 18 reads.

## Pages of a list

A list is cut into [[pages|index page]] of 64 entries, the last one shorter. Each page has a [[page row]] in the final
index. The row states the page's CRC and the bounds of its entries. These are their smallest and largest item, their
first and last tick and their latest end. A reader keeps the pages whose rows reach what it looks for and reads only those:

```rust
--8<-- "examples/example_drive/src/paged.rs:window"
```

Of the 15 pages of `phase_a`'s chunks, only one reaches the second either side of the fault. The query reads its 64
entries, checks them against the row and keeps the same two chunks. This takes about 9.4 KB in 2 reads, where the
whole list took about 198 KB. [Pages of a list](format.md#pages-of-a-track) gives the row's bytes.

A row also answers a query by item number. A reader that wants item 3 120 000 of `can0` keeps the pages whose rows
hold it with [`PageRow::holds_items`], then takes the entry whose `first_item` and `count` hold it. Item `j` of a
chunk is item `first_item + j` of its track. An item number counts a track's items over the whole recording, across
pieces. It therefore names the same item however the pieces are stored.

A page can be read later from the bytes alone with [`IndexPage::read_entries`], long after the reader that listed it
is gone. A page that fails its row is damaged. [`IndexPage::span`] names its bytes, and the other pages still read.

## Counting a list from its rows

A reader that lists a track's chunks keeps one chunk for each first item. An entry that holds no items, or starts
inside a chunk kept before it, is a copy and is passed over. The **group facts** of a list are what that reader keeps:
the chunks, the items, the bytes, the copies and the gaps between chunks. Each page row states the facts of its own
entries, so a reader adds them up without reading one:

```rust
--8<-- "examples/example_drive/src/paged.rs:facts"
```

The rows of `phase_a`'s chunks state 900 chunks of 22 500 000 samples in about 23 MB of blocks, with no copy and one
gap. The gap is the start of the piece, which begins at sample 67 500 000 and not at 0. Reading the rows takes about
1.7 KB in 1 read. [Group facts of a page](format.md#group-facts-of-a-page) lists what a row holds and when it leaves
the facts out. A reader then reads the entries of those pages.

## The series timeline

A reader that draws a series track needs the grid of each chunk: the tick of its first sample and the sample period.
A chunk's head states it, and reading every head of a long recording is slow. The final index states the grids
beforehand, as **stretches**. A stretch is a run of samples on one grid at one scale, and a gap or a new scale starts
the next:

```rust
--8<-- "examples/example_drive/src/paged.rs:stretches"
```

The last piece of the drive has one stretch, from sample 67 500 000 to 90 000 000. It takes about 64 bytes in 1
read, the stretch rows, with no chunk read. [`TapeReader::series_timeline`] builds the timeline from those rows alone,
so it reads neither a head nor the track's entries. The timeline reads about 64 bytes in 1 read, the same rows.
[Stretches of a series track](format.md#stretches-of-a-series-track) says when a piece leaves them out and the reader
reads the entries and heads.

The next chapter reads an events chunk in place, such as the frames on `can0` around the fault.
