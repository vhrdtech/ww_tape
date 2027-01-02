# ww_tape features and roadmap

This file is the one place where the status of ww_tape's features is kept. It lists what works, what is being built
and what is planned.

## How to use this file

- **Status** of each item:
  - ✅ done
  - 🚧 in progress or partly done (the item says what is missing)
  - 📋 planned
  - 💡 idea, not committed to
  - ⛔ blocked (the item says on what)
  - 🔍 probably done or obsolete, to check before closing
  - 🧪 done and tested on the host, still to check on hardware
  - 🐛 known bug, not yet fixed (the item says how to hit it)
- **Target** is the release an item is planned for. `v0.5` is WireWeaver's next release; no tag means not scheduled.
- **IDs** carry their area's prefix (`FMT-1`, `WRITE-6`) and are stable: never renumber or reuse one. A new item takes
  the next free number of its area.
- An item moved to another area takes a new id there. Its old id is never reused and gets a row under
  [Former ids](#former-ids), as do the `STD` and `TAPE` ids of the first entries.
- Use the ID in commit messages, CHANGELOG entries and code comments such as `// TODO(FMT-1): ...` in the source.
- When talking to people, name an ID with the slug of its heading, such as `FMT-4 index-close-tail`, never bare.
- IDs of other areas (`TR`, `API`, `INT`) belong to [WireWeaver](https://github.com/vhrdtech/wire_weaver). So do
  `ww_tap`, `ww_tape_bundle` and `tests/tape_identity`.
- Each area starts with a line on what it covers. Its items follow sorted by ID.
- An item's heading holds its status, ID, slug and target. A short list follows:
  - what works today, one fact per line;
  - `Lives in:` the crates, modules and types;
  - `Tested:` tests, golden files, fuzz targets and benches;
  - `Docs:` the pages to read;
  - `Open:` what is missing;
  - `Refs:` items of other areas and projects.
- History stays in git and the CHANGELOG.
- When work finishes, update its item in the same change: mark it ✅ and add a pointer to a page, crate or test.
  Never delete a done item.
- An item that turns out obsolete moves to [Dropped and superseded](#dropped-and-superseded) with a one-line reason.
- A new idea goes into its area with 💡 as its status. Small gaps in the code stay as `TODO` comments; only gaps that
  limit users or block a feature get an item.

## Format (`FMT`)

The bytes of blocks, records, chunks, sessions and the index, in the crate `ww_tape`.

### ✅ FMT-1 tape-blocks-records · `v0.5`

- A tape is a run of blocks: a 32-byte header, records and a CRC-32C, never padded.
- A record holds a track, a time delta, a length and the item's bytes, stored raw or as lz4.
- A block of a later version or an unknown kind is checked and skipped by its length, not taken for damage.
- No block names its producer: WireWeaver's link tap and eventfull both write tapes.
- Lives in: `ww_tape` (`Block`, `HEADER_LEN`), `ww_tape::stream`, `ww_tape::walk`.
- Tested: golden files `v1.hex`, `v1-coded.hex`; tests cut and flip every byte; fuzz targets `tape-reader`,
  `tape-reader-hostile`, `tape-records-hostile`.
- Docs: [Blocks](docs/blocks.md#blocks).
- Open: preallocating piece files. The tape must then state its reserved room, for lookups take a blank end of a file
  for lost bytes.
- Refs: TR-14 (WireWeaver's link tap), eventfull CORE-19.

### ✅ FMT-3 chunk-blocks · `v0.5`

- A chunk block holds one stretch of one track's events or samples, read in place.
- Its head places it in its track without an index and has a CRC of its own.
- The payload has a CRC per 64 KiB segment (`SEGMENT_SHIFT`), so a flipped bit costs one segment.
- In an aligned file every chunk payload starts on a 4 KiB boundary, and small blocks fill the gaps.
- Lives in: `ww_tape::chunk` (`Chunk`, `ChunkHead`).
- Tested: golden file `v1-chunks.hex`; `chunk::tests`, `pieces.rs`; fuzz targets `tape-chunk`, `tape-chunk-hostile`.
- Docs: [Chunks from columns](docs/columns.md).

### ✅ FMT-4 index-close-tail · `v0.5`

- A checkpoint index every 4 MiB (`DEFAULT_CHECKPOINT_BYTES`) lists the blocks since the one before, so a crash costs
  at most the open chunk.
- A checkpoint holds 8737 entries; blocks beyond them get further checkpoints right after it. A reader of an unclosed
  piece reads the blocks before a full newest checkpoint that no checkpoint lists, as older files have them.
- Where an older index block is damaged, a reader scans the blocks before it and names each stretch it could not read.
- Where a final index block of a closed piece is damaged, a reader finds its blocks the same way, once per piece.
  `TapeReader::index_loss` names the block, the bytes scanned and each stretch not read.
  A page read later without the reader (`IndexPage::read_entries`) is found so too.
- `TapeReader::lost_stretches` names every stretch that no list of a piece covers. It says how many data blocks are
  missing there, by the block numbers around it; 0 when only an index or a close lay there.
- A writer that resumes such a piece takes no value as the newest where a stretch was not read.
- A closed piece ends with a final index sorted by track, a close block and a fixed tail, found from the file's end.
- The close holds a BLAKE3 hash of the piece's content.
- Offsets count from the start of the piece, so pieces placed back to back keep their indexes.
- At the end of a piece the writer sorts the places of its entries, and copies those of one final block at a time.
- Lives in: `ww_tape::index`, `ww_tape::piece` (`Close`, `Tail`).
- Tested: golden file `v1-index.hex`; `index::tests`; `checkpoint_full.rs`, `checkpoint_damaged.rs`,
  `index_damaged.rs`, `lost_stretches.rs`, `writer_allocations.rs`; fuzz targets `tape-index` and `tape-index-hostile`.
- Docs: [Index, close and tail](docs/format.md#index-close-and-tail).

### ✅ FMT-6 series-tracks · `v0.5`

- A track holds either events or a series.
- A series track states the type of one value, its period and the scale of the stored numbers.
- The period is an exact ratio of ticks per sample.
- A batch of fixed-point values becomes chunk columns without a float.
- A series track has no records: each chunk carries its own grid and scale (FMT-10).
- Lives in: `ww_tape::series`.
- Tested: golden file `v1-series.hex`; `series.rs`; fuzz targets `tape-series`, `tape-series-hostile`.
- Docs: [Series](docs/series.md).

### ✅ FMT-7 raw-media-sessions-gaps · `v0.5`

- Every block carries a session tag, and seq numbers count per session, so stale blocks of an earlier session end
  the data.
- Blank bytes are 0x00 or 0xFF (`is_blank`).
- A blank or damaged stretch followed by the session's next block is a gap, not the end.
- A block seen twice with the same bytes is dropped; with other bytes the later one wins and is reported.
- Lives in: `ww_tape::session`, `ww_tape::walk`, `Medium::Raw`.
- Tested: `media.rs`; fuzz target `tape-reader-hostile`.
- Docs: [Where the data ends on a raw card](docs/raw_media.md).

### ✅ FMT-8 pieces-padded-4kib · `v0.5`

- A closed piece is a multiple of 4 KiB long: the writer pads the close block, which states its padding.
- Pieces so clone back to back into one file on btrfs and XFS, with nothing between them.
- Blocks inside a piece stay unaligned.
- Lives in: `ww_tape::piece` (`Close`).
- Tested: `piece::tests::close_padding_ends_the_piece_on_4_kib`, `pieces.rs` (`closed_pieces_clone_back_to_back`).
- Docs: [The 4 KiB end and cloning](docs/pieces.md#the-4-kib-end-and-cloning).

### ✅ FMT-10 chunk-own-grid-scale

- A series chunk's head carries its grid and scale, so the chunk times and scales its samples alone.
- A track's timeline is built from chunk heads in any order: it checks each chunk against its neighbours and names
  the gaps. Chunks of one grid and scale whose samples overlap join, as in a final index's stretch rows.
- `TapeReader::series_timeline` builds it from the index, reading a head only where a grid starts (FMT-16).
- Lives in: `ww_tape::series`, `ww_tape::reader`.
- Tested: `series.rs`; fuzz targets `tape-series`, `tape-series-hostile`.
- Docs: [Grids](docs/series.md#grids-where-samples-are-in-time).

### ✅ FMT-11 track-relations

- A track's items relate to another track's items by a named relation, such as a source, a parent or a context.
- The writer gives the meaning; ww_tape stores the values as a chunk column.
- A relation that never decreases is searched by lower bound, and the writer keeps it in order across cuts and
  resumes.
- A caller may accept a break in that order: the tape marks it (`FLAG_RELATION_BREAK`), and readers refuse a decrease
  that is not marked.
- Lives in: `ww_tape::writer::relations`, `RelationSet`, `RelationIndex`.
- Tested: `relations.rs`; fuzz targets `tape-times`, `tape-index`; bench `relations`.
- Docs: [Relation columns](docs/format.md#relation-columns).
- Open: postings and dictionary blocks (`RelationIndex::Postings`, `Dictionary`, block kinds 11 and 12 reserved), and
  values stored only in the index (`RelationIndex::IndexOnly`).

### ✅ FMT-13 series-sample-flags

- A series chunk keeps its samples' flag words as runs of samples sharing a word, in a `Flags` column of codec
  `FLAG_RUNS`.
- Only a chunk with a flagged sample has the column, so an unflagged series keeps its bytes.
- A chunk holds at most `FLAG_RUNS_MAX` (4096) runs; the writer completes it before one more.
- Readers take the runs per chunk (`Chunk::flag_runs`, `SeriesSamples::flag_runs`), and summaries derive their flags
  from them.
- Lives in: `ww_tape_codecs::flag_runs`, `ww_tape::chunk`.
- Tested: golden file `v1-series.hex`; `series_flags.rs`, `mux_resume.rs`; fuzz targets `tape-flags`,
  `tape-flags-hostile`.
- Docs: [Sample flags](docs/format.md#sample-flags).

### ✅ FMT-14 integrity-levels-seal

- A piece names its level in its head: `Full` computes every CRC and hash, `CrcOnly` no hashes, `None` no payload
  CRCs either.
- Below `Full` the hashes hold zero and each index entry is marked unhashed.
- At `None` each chunk is marked `FLAG_PAYLOAD_UNCHECKED` and reads as `Checked::Unprotected`.
- Chunk head CRCs and every structure block stay checked, so framing, resume and salvage work at every level.
- Verify checks the structure, the chain check links by id (`ChainLink::Unproven`), and `range_hash` hashes the
  chunks' bytes.
- A seal raises a closed piece to `Full`, byte for byte what a `Full` writer writes from the same calls.
- Seals: `TapeWriter::seal_on`, `MemPieces::seal` (a sealed copy swapped in), `ww_tape_fs::writer::seal` (in place,
  each piece head written last).
- Lives in: `ww_tape::writer::seal`, `Integrity`.
- Tested: golden files `v1-level-full.hex`, `v1-level-crc-only.hex`, `v1-level-none.hex`; `integrity.rs`; fuzz
  targets `tape-seal`, `tape-resume` at every level; bench `levels`.
- Docs: [Fewer checks, sealed later](docs/integrity.md).

### ✅ FMT-15 grid-fixed-axes

- A `GridDef` takes up to 31 fixed axes beside time (`GRID_FIXED_AXES_MAX`), each cut into tiles, with regular or
  listed coordinates and a downsample flag.
- A series is the grid of no fixed axes and writes the bytes it wrote before.
- A chunk holds one tile, and its head carries the tile's coordinates.
- Its index entry packs them into a tile number: bit fields of ⌈log2(tiles)⌉ bits per axis in a u128.
- `TapeReader::grid_tiles` finds the chunks of a time range and a box of cells from the index alone.
- Index entries are 128 bytes (`ENTRY_LEN`) with bytes 120..128 reserved; readers read the first 120
  (`ENTRY_READ_LEN`), so pieces of 120-byte entries still read.
- `GridHandle` (`TapeMux::grid`, `grid_box`) splits a time step into the open chunk of each tile, and completes the
  tiles' chunks together by steps, bytes or latency.
- Edge tiles hold the cells left over, and a tile no box holds is never written.
- A step that fits no chunk is refused, never split.
- Each tile has a time pyramid of its own: summary blocks of kind 17 (`BlockKind::TileSummary`) with the tile's
  coordinates, indexed by tile number.
- `TapeReader::grid_summaries` finds a level's blocks of the tiles in a box; `region_timeline` merges them, weighting
  each tile by cells times steps.
- Space overviews: level k halves every downsampled axis k times, each cell holding the min, max and mean per channel.
- One overview chunk per level follows each tile chunk; `TileLayout::level_for` picks the level for a pixel size.
- A resumed mux rebuilds the tile trees as it does the series trees.
- Lives in: `ww_tape::grid` (`TileLayout`), `ww_tape::series` (`GridDef`), `ww_tape::reader::grid`,
  `ww_tape_mux::grid`, `ww_tape_summary::region`, `ww_tape_summary::overview`.
- Tested: golden files `v1-index.hex`, `v1-grid-{1,2,5,31}.hex`, `v1-grid-summary.hex`, `v1-overview.hex`; tests
  `grids.rs`, `mux_grids.rs`, `mux_grid_summaries.rs`, `mux_grid_overviews.rs`, `reserved.rs`, `grid::tests`,
  `index::tests`, `tile_tests`; fuzz targets `tape-grid`, `tape-grid-hostile`, `tape-index`, `tape-summary`,
  `tape-summary-hostile`.
- Docs: [Fields and images over time](docs/grids.md), [Fixed axes and tiles](docs/format.md#fixed-axes-and-tiles),
  [Summaries of tiles](docs/format.md#summaries-of-tiles), [Space overviews](docs/format.md#space-overviews),
  [Index entries](docs/format.md#index-entries).
- Refs: BOOK-5 (the book chapter).

### ✅ FMT-16 grid-start-marks

- A series chunk of level 0 is a grid start where its grid or scale changes or it comes out of sample order.
- It carries `FLAG_GRID_START` in its header and bit 3 in its index entry, the bits an events chunk's relation break
  takes.
- `TapeReader::series_timeline` builds a track's timeline from the entries, and `verify` checks the marks.
- The timeline reads a head only at a mark, a piece's start, lost samples, a chunk out of file order or ticks that
  don't fit.
- `GridFollow` is that rule, public for readers that keep their own chunk lists.
- The writer marks its own chunks, refuses a caller's chunk marked otherwise than due (`mark_grid_start`) and
  restamps a relayed one.
- Resumes and cuts keep the grids.
- Lives in: `ww_tape::series` (`follow.rs`), `ww_tape::reader`, `ww_tape::index`.
- Tested: `grid_starts.rs`; fuzz target `tape-series-hostile`.
- Docs: [Grid starts](docs/format.md#grid-starts).

### ✅ FMT-17 header-flags-only-mark

- A flag only marks: a reader that doesn't know it reads every byte of the block right.
- A body read another way is a block kind of its own, which such a reader skips as good.
- Coded records are kind 15 (`BlockKind::CodedRecords`), keyed puts kind 16 (`KeyedPuts`), tile summaries kind 17
  (`TileSummary`); header bits 0, 5 and 6 are retired.
- Header bits 1 and 3 belong to the block contract: a bit-1 block (`FLAG_REPEAT`) holds state outside the seq order,
  whatever its kind.
- A reader skips an unknown kind with bit 3 as `Checked::Unchecked`, and never resumes at one after damage.
- Lives in: `ww_tape` (`BlockKind`, the `FLAG_` constants).
- Tested: `keyed.rs`, `grid_summaries.rs`, `reserved.rs`; fuzz targets `tape-keyed-hostile`, `tape-summary-hostile`,
  `tape-records-hostile`.
- Docs: [Header flags](docs/format.md#header-flags).

### ✅ FMT-18 index-track-pages

- A final index splits each list of a track (FMT-22) into pages of p entries; p is stated in the block
  (`IndexPolicy::page_entries`, 64 by default).
- Each page has a row: its entries' CRC, item and tick range, latest end and range relation. A list's rows have their
  own CRC, outside the head's.
- `TapeReader::track_pages` reads only the head and one track's rows, `TapeReader::list_pages` one list's; `TapeReader::page_entries` reads one page,
  checked by its row. Pages hold file order, so a lookup picks pages by their rows.
- `TapeReader::piece_pages` lists every track's pages, reading each final block's head and rows once.
- `IndexPage::read_entries` reads a page from the bytes and its `PieceInfo` alone, without a reader.
- `IndexPage::span` says where a final page's entries lie, so a reader can name a damaged page.
- `index::in_file_order` checks the entries of several pages merged, as `TapeReader::entries` does.
- A final index written before pages is skipped: its close names it by kind 0. Its piece reads from its checkpoints
  or a scan, and verify checks hashes and rows without it (FMT-21). Verify checks every row.
- Lives in: `ww_tape::index` (`PageRow`, `IndexPage`), `ww_tape::reader` (`pages.rs`).
- Tested: `pages.rs`, `index/tests.rs`; fuzz targets `tape-index`, `tape-index-hostile`.
- Docs: [Pages of a track](docs/format.md#pages-of-a-track).

### ✅ FMT-19 index-series-stretches

- A final index states the stretches of each series track. A stretch is a run of samples of level-0 chunks on one
  grid and scale, with its end ticks and its grid. The rows have their own CRC, outside the head's.
- The writer keeps them as it places chunks, with no work per sample. A resume, a cut and an append after a close
  keep them; a resumed piece's close writes the whole list again.
- A track whose grids the writer doesn't know states none. A damaged chunk a resume keeps, two grids over the same
  samples or a scale longer than `STRETCH_SCALE_LEN_MAX` bytes does that.
- `TapeReader::series_stretches` reads them. `series_timeline` of a closed piece reads no chunk head.
- Without stretches, or where a chunk's ticks don't fit its stretch, the timeline follows `GridFollow` and reads heads.
- Verify checks every series chunk against its stretch, and that the stretches hold exactly the chunks' samples.
- Lives in: `ww_tape::index` (`StretchRow`, `TrackStretches`, `stretches.rs`), `ww_tape::reader` (`stretches.rs`).
- Tested: `stretches.rs`, `series.rs`, `grid_starts.rs`, `index/tests.rs`; fuzz targets `tape-index`,
  `tape-index-hostile`.
- Docs: [Stretches of a series track](docs/format.md#stretches-of-a-series-track).

### ✅ FMT-20 index-row-lengths

- An index head states how long its fixed part, an entry, a directory list, a page row and a stretch row are.
- A reader reads each row by its first bytes and skips the rest, so a later field at a row's end is an addition.
- A head stating a length shorter than this build's is refused. A CRC covers the bytes as stored.
- An entry flag at byte 15 must be understood: an unknown one refuses the entry. A flag a reader may ignore goes past the entry's length.
- The writer writes this build's lengths; `write_index_as` writes longer ones, to test a reader with.
- Lives in: `ww_tape::index` (`RowLens`, `rows.rs`).
- Tested: `index/tests.rs`, `reserved.rs`; fuzz targets `tape-index`, `tape-index-hostile`.
- Docs: [Index entries](docs/format.md#index-entries).

### ✅ FMT-21 unknown-kinds-skipped

- A block of a kind this build doesn't know reads by its length and is listed as `BlockKind::Other`. Resume, close
  and verify keep it.
- A seal copies such a block as it is when its CRC was checked. One marked `FLAG_PAYLOAD_UNCHECKED` is refused: its
  CRCs can't be filled.
- A summary block of a tree this build doesn't know reads by its CRC. The index lists it with its tree byte and no
  track, `Block::summary_tree` names the tree and `Summary::read` says `SummaryError::UnknownTree`. A scan and a
  resume go on past it; a writer refuses such a block from a caller.
- An index head states its kind at byte 56 and flags at 57; a close states its final index's kind at byte 33. An index
  of a kind this build doesn't know is `IndexError::UnknownKind`. A reader skips it and takes the piece from its
  checkpoints or a scan; `PieceInfo::unknown_index` names it. Opening reads no index block to learn its kind.
- Verify of a piece whose final index is of another kind checks its hashes, rows and order, not the index;
  `Verification::final_unknown` says so. A resume keeps such a block; a writer going on after its close lists the
  whole piece in its own final index. A seal copies one in the piece and writes its own end over a final index a
  close names.
- Lives in: `ww_tape::writer` (`seal.rs`, `resume`), `ww_tape::summary` (`SummaryHead::read`), `ww_tape::Block`,
  `ww_tape::index` (`IndexKind`), `ww_tape::piece` (`Close::final_unknown`), `ww_tape::reader` (`unknown_final.rs`).
- Tested: `writer/seal_tests.rs`, `reserved.rs`, `integrity.rs`, `ww_tape_summary` `tests.rs`, `head_tests.rs`,
  `index/tests.rs`; fuzz targets `tape-index-hostile`, `tape-bytes`.
- Docs: [Versions and unknown blocks](docs/format.md#versions-and-unknown-blocks).

### ✅ FMT-22 index-entry-lists

- A final index splits each track's entries into lists by block kind, summary tree and level (`ListKey`), each in
  file order. State records list at level 0.
- Each list has its own directory row stating its kind, tree and level, its own entries' CRC, page table and rows CRC.
- `TapeReader::list_pages` and `TapeReader::list_entries` read one list: listing one level of a summary tree reads
  that level's rows and pages alone. `track_pages`, `piece_pages` and `page_entries` return pages that name their
  list (`IndexPage::key`).
- `TapeReader::entries` and `track_entries` keep file order, merging a track's lists by offset.
- A series track's stretches (FMT-19) belong to its list of level-0 chunks (`ListKey::SERIES`).
- Verify holds a place per list, at most `VERIFY_LISTS_MAX`, and checks each entry against the list it is filed in.
- Lives in: `ww_tape::index` (`ListKey`, `TrackList`, `lists.rs`), `ww_tape::reader` (`pages.rs`, `verify.rs`).
- Tested: `series.rs`, `pages.rs`, `range_hash.rs`, `index/tests.rs`; fuzz targets `tape-index`, `tape-index-hostile`.
- Docs: [Lists of a track](docs/format.md#lists-of-a-track).

### ✅ FMT-23 index-page-group-facts

- Each page row of a final index states the group facts of its entries, as a chunk directory keeps them by first item.
- The facts are the chunks kept, copies passed over, items, bytes, the largest block, gaps and the step.
- A row says whether no entry of its page ends the list (sane), and the one track number of its entries.
- A page out of first item order states no facts; its reader reads its entries.
- `KeptFacts::of_rows` adds up a list's facts from its rows alone; `push_row` and `push` mix rows and entries.
- Verify and page reads check each row's facts against its entries.
- Lives in: `ww_tape::index` (`KeptFacts`, `PageRow`, `pages.rs`).
- Tested: `index/kept_tests.rs`, `pages.rs`; fuzz targets `tape-index`, `tape-index-hostile`.
- Docs: [Group facts of a page](docs/format.md#group-facts-of-a-page).

### ✅ FMT-24 index-state-track-lists

- A final index lists the definitions apart from the puts, and each state track's puts in lists of their own.
- A state entry holds its record's time in all three tick fields and its item hash at bytes 32..48.
- A page row of a state track's puts therefore states their smallest and largest tick.
- A reader refuses a state entry whose tick fields differ, as an entry of the earlier layout held its hash there.
- A lookup of a definition reads the definitions' pages only, a lookup of a state track's record that track's.
- A lookup by tick reads only the pages whose rows reach the tick, newest first (`state_at_tick`).
- The puts of a state track within a tick range read only the pages reaching the range (`state_entries_in`).
- Lives in: `ww_tape::index` (`ListKey::state_track`, `IndexBlock::state_lists`); `ww_tape::reader`
  (`definition_pages`, `state_pages`, `state_at_tick`, `state_entries_in`).
- Tested: `index/tests.rs`, `definitions.rs`, `state_lists.rs`; golden files; fuzz targets `tape-index`,
  `tape-index-hostile`, `tape-state-hostile`.
- Docs: [State entries](docs/format.md#state-entries).

### ✅ FMT-25 fixed-layouts-in-place

- Each fixed head and row is a struct of little-endian fields, read and written in place.
- They are the block header and the summary head; the index head, entries, lists, page rows and stretch rows.
- The chunk head, its grid, column entries and segment CRCs are too.
- So are the piece head, close record, tail and append head with their rows.
- A row longer than its layout, of a length the block states, is read by its known prefix (`Rows`).
- The layouts derive zerocopy's traits; ww_tape's own code holds no `unsafe`.
- Bytes as written are unchanged: golden files, fuzz seeds and book outputs pin them.
- Lives in: `ww_tape` (`header`), `ww_tape::index` (`wire`, `rows`), `ww_tape::chunk`, `ww_tape::piece` and
  `ww_tape::summary` (`wire` each).
- Tested: golden files; `index/tests.rs`, `chunk/tests.rs`, `piece/tests.rs`, `summary/head_tests.rs`; fuzz targets
  `tape-index`, `tape-chunk`, `tape-summary`, `tape-reclose` and their hostile targets; bench `index_rows`.

### ✅ FMT-26 index-page-put-counts

- Each page row of a state track's puts states how many are not a copy, in a u32 at byte 108 (flag bit 4).
- A put is a copy when its time and item hash equal those of the put before it in its list.
- That is what a reader drops when it compares each record with the last one it kept of its track.
- The first put of a page compares with the last of the page before; flag bit 5 says it is a copy.
- A list's first page compares with the list's last put in an earlier final block or before a close.
- At a cut or a resume, it compares with the newest put of the piece before.
- A reader numbers a state track's puts from the rows alone; verify checks each count against the entries.
- A page row is 112 bytes, its length stated in the head (FMT-20).
- Lives in: `ww_tape::index` (`PagePuts`, `PutKey`, `PageRow::puts`), the writer's indexer and kept state.
- Tested: `index/tests.rs`, `state_lists.rs` (copies at uses, first copies and cuts over a chain); golden files; fuzz
  targets `tape-index`, `tape-index-hostile`.
- Docs: [Puts that are not a copy](docs/format.md#puts-that-are-not-a-copy).

### ✅ FMT-27 timeline-from-stretch-rows

- `TapeReader::series_timeline` of a closed piece that states the track's stretches (FMT-19) builds the timeline from
  those rows alone. It reads neither the track's entries nor a chunk head.
- A piece without stretches, or a row whose ticks don't fit its grid or that the timeline refuses, is read by the
  entries as before.
- The timeline from the rows is the one from every head: chunks of one grid and scale that overlap join in both
  (FMT-10).
- The drive's `phase_a` timeline reads 64 bytes in 1 read, from 196 504 bytes in 2.
- Lives in: `ww_tape::reader` (`stretches.rs`, `timeline_of`).
- Tested: `stretches.rs` (stretch rows against a walk's entries and every head, overlaps, a grid too close),
  `series.rs`, `grid_starts.rs`; fuzz target `tape-series-hostile` (rows against every head).
- Docs: [Reading the timeline](docs/format.md#reading-the-timeline).

### ✅ FMT-28 format-version-two

- `VERSION` is 2. Version 2 is version 1 with the final index of FMT-22, FMT-23, FMT-24 and FMT-26.
- A piece of any other version, older or newer, is listed with its version and refused (`ReadError::Version`).
  Its head, entries, verify and `chain` are refused, as are a writer's, file writer's and chain's resume.
- The goldens are named by version (`golden/v{VERSION}*.hex`); those of version 1 stay as fixtures.
- A compatible wire revision writes the goldens it changed beside them (`golden/v2-w2.1-*.hex`); the older ones are read
  by a test.
- `ww_tape_golden::check` compares a test's bytes against its golden; its update refuses to change a golden the
  latest `v*` tag holds.
- Lives in: `ww_tape` (`VERSION`, `reader`), `ww_tape_golden`.
- Tested: `old_versions.rs` (every older golden and each tape of `tests/it/data/` refused), `ww_tape_golden` tests
  (a released golden refused in a scratch repository).
- Docs: [Versions and unknown blocks](docs/format.md#versions-and-unknown-blocks).

### ✅ FMT-29 short-closes

- A close after an append holds only the track rows changed since an earlier close, its base, which it names.
- Close n rests on n less the largest power of 16 dividing it: all rows are read from at most 15 closes per digit.
- An append to a piece of many tracks adds what it writes and one 4 KiB page, not a row per track.
- Only a close that makes the piece shorter is short; one that a cut writes is full.
- Its version byte is 3, so releases up to 0.32 refuse the piece. Pieces of those releases read and are written on.
- A base that doesn't read is told (`PieceInfo::rows_lost`); the blocks still read.
- Lives in: `ww_tape::piece::rows`, `ww_tape::piece` (`ShortClose`), `ww_tape::reader`, `ww_tape::writer`.
- Tested: `short_closes.rs` (bytes per append, reads per open, a damaged base, a crash at any byte, a piece of
  0.32.0), `piece::rows::tests`, golden files `v2-short-closes.hex`, `v2-w2.1-short-closes-no-copies.hex`; fuzz targets `tape-reclose`, `tape-index-hostile`.
- Docs: [Short closes](docs/format.md#short-closes).

## Tracks, clocks and definitions (`TRACK`)

Clocks, track identity, definitions on track 0, state, what items are and how tracks are numbered, in the crate
`ww_tape`.

### ✅ TRACK-1 clocks-typed-items · `v0.5`

- A record's time is a signed 64-bit tick count of its track's clock.
- Times are deltas per clock, so a block reads alone and holds no wall time.
- A clock has a stable key and an exact rate and resolution.
- A clock map turns one clock's ticks into another's with a named rounding.
- A track names its clock, its dimensions and its item type; a typed item carries any WireWeaver value by that type.
- Lives in: `ww_tape::clock`, `ww_tape::describe` (`ClockMap`, `TrackDef`).
- Tested: `clock.rs`, `definitions.rs`.
- Docs: [Clocks and ticks](docs/clocks.md#clocks-and-ticks).

### ✅ TRACK-2 track-identity-name-path · `v0.5`

- A track's key hashes the names of its resource, its array indices and the keys of keyed arrays.
- Two runs that number things differently so get the same ids.
- A resource renamed with `#[moved_from]` keeps its key; one moved to another trait gets a new key.
- Lives in: `ww_tape::numbers` (`TrackKey`, `TrackId`); WireWeaver's crate `ww_tape_bundle` computes the names from an
  API bundle.
- Tested: WireWeaver's `tests/tape_identity`.
- Docs: [Track identity](docs/format.md#track-identity).
- Refs: API-67, INT-17.

### ✅ TRACK-3 definitions-track-0 · `v0.5`

- Definitions are plain records on track 0: the producer, the layout, bundles, clocks, maps, tracks and typed items.
- Each has a slot, and the newest record per slot counts.
- The application holds its definitions (`Definitions`) and passes them with each write; data of a track it does not
  hold is refused.
- A state item is put again only where the same item does not lie close behind.
- The index lists state records, so a reader looks state up anywhere, damage included.
- A definition holds up to `STATE_ITEM_MAX` bytes, 65,535 a part without `std`; a longer one is refused when defined.
- Lives in: `ww_tape::describe`, `ww_tape::open` (`Definitions`), `ww_tape::state`, `ww_tape::reader::state`.
- Tested: `definitions.rs`, `puts.rs`, `long_bundles.rs`; fuzz targets `tape-state-hostile`, `tape-records-hostile`;
  bench `tracks`.
- Docs: [Definitions](docs/definitions.md#what-a-definition-says),
  [State tracks](docs/tape.md#state-tracks-and-near-use).

### ✅ TRACK-4 what-items-are

- A track's definition says what its items are (`Items`): a WireWeaver stream's values, a ShrinkWrap type, plain
  bytes, numbers or a foreign format.
- A foreign format has a name, a media type and a version, and may carry its schema in the tape.
- Numbers are of an element the definition describes, of any width and byte order; series samples are numbers too.
- `Items` is evolvable: a variant from a newer ww_tape reads as unknown, and the rest of the definition stays intact.
- Lives in: `ww_tape::describe` (`Items`).
- Tested: `raw.rs`, `iq8.rs`, `series.rs`; fuzz targets `tape-series`, `tape-samples`, `tape-samples-hostile`.
- Docs: [What a track's items are](docs/items.md#what-a-tracks-items-are),
  [Items of a track](docs/format.md#items-of-a-track).

### ✅ TRACK-5 definitions-carried-new-piece

- A cut puts the definition of every track the new piece's head carries right after the head, with its clocks, maps
  and bundles.
- Dropping older pieces so keeps a quiet track's kind, clock and label.
- The carried definitions come in blocks of at most 4 KiB (`CARRIED_BLOCK_LEN`), so damage costs only those tracks.
  Blocks of keys grow past that only where the keys would take more than half a run.
- Past the index policy's room the tracks with the oldest data are left out: the head marks them, and a reader names
  them (`DefinitionsAt::not_carried`).
- A state track's newest item is carried beside its definition.
- After a resume too: the item is read from before the close of the piece resumed, or from the pieces before it.
- Bytes that no block or entry explains leave every plain state item unknown to a resumed writer until its next put.
- A lookup in the piece closed after them names those bytes (`uncovered`), for items, definitions and keys.
- Lives in: `ww_tape::writer::carried`.
- Tested: golden files `v1-not-carried.hex`, `v1-carried-state.hex`; `quiet.rs`, `state_carry.rs`, `gap_resume.rs`; bench `carried`.
- Docs: [The definitions a new piece carries](docs/carried_definitions.md),
  [What they cost](docs/carried_definitions.md#what-they-cost).

### ✅ TRACK-6 layout-producer-copies

- Every call that puts a definition or a state item also keeps track 0's copies of the layout and the producer.
- The first copy comes 4 KiB on (TRACK-12), later ones 1 MiB apart (`COPY_SPACING`).
- Losing a piece's first blocks so loses neither, and a scan past the newest checkpoint takes its gap rules from the
  copy.
- A raw-media walk that starts before the first copy gets them from `OpenOptions::layout`.
- Lives in: `ww_tape::writer::near`.
- Tested: `head_copies.rs`.
- Docs: [When bytes go bad](docs/damaged_pieces.md#the-first-4-kib-lost).

### 🚧 TRACK-7 numbers-from-definitions

- An application defines a track or a clock without a number (`TrackSpec`, `ClockSpec`), and `Definitions` gives it
  the lowest number not taken.
- The same track identity (key, dimensions, owner) or clock (key, owner) gets its number back, also after a close.
- One clock key of two owners is two clocks, each with its number, definition and maps (`ClockDef::owner`, `w2.1`).
- A cut carries the clocks of more owners than a run has blocks (4096), and leaves none out for it.
- A number never goes to another track or clock.
- A resume reads the numbers back (`Resumed::numbers`, `Definitions::with_numbers`); a chain's resume reads every
  piece present and counts unread definitions (`Resumed::numbers_unread`).
- A track or clock defined only in a removed piece loses its number.
- A reader finds a track's number by its id (`DefinitionsAt::track_number`) and a clock's by its key (`clock_number`),
  each with its owner.
- Lives in: `ww_tape::open` (`Definitions`, `Numbers`), `ww_tape::writer::resume`.
- Tested: `chain_numbers.rs`, `clock_owners.rs`; `old_versions.rs` (tapes of `w2.0` read without owners).
- Docs: [Number, key and id](docs/tracks.md#number-key-and-id),
  [The definitions an application holds](docs/definitions.md#the-definitions-an-application-holds).
- Open: `TapeWriter::resume_on` alone, outside a chain, reads a closed piece's numbers only from its head's puts and
  after its last close.

### ✅ TRACK-8 keyed-state-tracks

- A keyed state track (`TrackRepeat::Keyed`) holds one slot per key of at most 1024 bytes (`STATE_KEY_LEN_MAX`), the
  newest record per key in force.
- `put_key` and `delete_key` put a key's value or end it, on the writer, a chain and the mux's `StateHandle`.
- The index lists each record by its key's first 8 bytes, length and 64-bit hash.
- `key_entries` and `key_slots` find a key's records and a prefix's live keys from the index alone.
- `key_at`, `key_history` and `keys_at` read the records; the full key decides a hash collision.
- A cut carries every live key into the new piece and never leaves a keyed track out.
- It marks the head row (`TrackStart::keys_carried`) when the writer knew every key, so a piece read alone holds the
  keys in force at its start.
- A reader names a piece without them (`KeysAt::not_carried`).
- Refused: a put that would make the carry too large (`InputError::CarryFull`), a key with another live key's id
  (`DescribeError::KeyCollision`).
- A resume tells the first group of puts after a cut from the cut's carry; a carried record is stale only behind a later
  one.
- The end of a piece puts the carry again that a crash took and no call put.
- `PieceChain::remove` closes a piece that holds its carry alone before the pieces before it go.
- It first cuts to a new piece when an older version closed the last one without its carry, and is refused where it can't.
- A chain's resume compares carried keys with those of the piece before, so a stale carry is mended by the next cut.
- Lives in: `ww_tape::writer::keyed`, `ww_tape::state`, `ww_tape::reader::state`.
- Tested: golden files `v1-keyed.hex`, `v1-keyed-carried.hex`; `keyed.rs`, `keyed_carry.rs`, `keyed_carry_torn.rs`,
  `keyed_groups.rs`, `state_cuts.rs`, `state_model.rs`, `state::tests`, `index::tests`; fuzz targets `tape-keyed`, `tape-keyed-hostile`.
- Docs: [Keyed state tracks](docs/format.md#keyed-state-tracks), [State entries](docs/format.md#state-entries).

### ✅ TRACK-9 definitions-written-twice

- A track whose definition says `defined_twice` has every definition it needs written twice: its clock chain, its
  bundles and its own.
- The first record goes into a block marked `FLAG_TWICE` inside its run.
- Its copy follows right after the block that ends the run and belongs with no other block.
- In a piece under 1 MiB each definition so reads after any one damaged block.
- A resume writes the copies a crash cut off, so the bytes equal those written without the crash.
- Lives in: `ww_tape::writer::twice`.
- Tested: `definitions_twice.rs`.
- Docs: [Definitions written twice at once](docs/format.md#definitions-written-twice-at-once).

### ✅ TRACK-10 bytes-tracks

- A track of `TrackKind::Bytes` holds values of any length, each written streamed as parts and read whole with its
  BLAKE3 hash checked.
- A part is an events chunk of one item, its bytes first.
- A flags word marks a value's first part and its seal; the seal holds the length and hash.
- `BytesWriter` cuts a value into parts for a writer or a chain; the mux's `BytesHandle` (`TapeMux::bytes`) sends them
  through its queue.
- Either holds one part's bytes at a time.
- `read_value` finds the parts by number in each piece's index, never by byte offset, across cuts and piece files.
- A value written after a close reads at once, before the next close.
- A torn value, or one with parts in a removed or lost piece, reads as absent with nothing handed out.
- A damaged part is named by its chunk. Under `Integrity::None` only the value's hash catches a changed byte.
- Lives in: `ww_tape::bytes_track`, `ww_tape_mux::bytes`.
- Tested: golden file `v1-bytes.hex`; `bytes.rs`, `ww_tape_fs/tests/heap/bytes.rs` (2 GiB in 32 MiB); fuzz targets
  `tape-bytes`, `tape-bytes-hostile`.
- Docs: [Bytes tracks](docs/format.md#bytes-tracks).

### ✅ TRACK-12 first-copies-4kib

- Every definition and plain state item first written in a piece gets a copy `NearPolicy::copy_first` (4 KiB) on,
  without waiting for a use. The distance counts from the end of the block that holds the first record.
- Any one sector lost so leaves a record of each definition, however long it is.
- The next call that writes a run writes it; the layout and the producer get theirs the same way.
- A close and a cut write those due by then before the index, so a piece of one long chunk holds each twice.
- Losing a piece's first 4 KiB so loses no definition, and a raw-media walk reads past gaps without
  `OpenOptions::layout`.
- A use brings a copy by where its call starts, so a long item put with it brings none early.
- Later copies come at uses 1 MiB apart; `StatePolicy::DEFAULT.copies` is 2.
- Keyed items and group records get copies at uses only.
- A piece holds a definition once when it ends within 4 KiB of the end of its block.
- Lives in: `ww_tape::writer::near` (`NearPolicy`), `ww_tape::writer::end_copies`, `ww_tape::describe` (`StatePolicy`).
- Tested: `first_copy.rs`, `end_copies.rs`, `head_copies.rs`, `definitions_twice.rs`, example_drive `damage.rs`.
- Docs: [Puts and copies](docs/format.md#puts-and-copies),
  [The first 4 KiB lost](docs/damaged_pieces.md#the-first-4-kib-lost).

- ✅ **TRACK-13 Saved types on a wire line**

  `Describe` and the types it names, such as `TypedItem` and `Dimension`, are on WireWeaver's wire line 2, at `w2.1`, declared in `ww_tape/Cargo.toml` (`ww_tape::WIRE`). A crate that saves them in its own files, such as eventfull's project files, compares them by that line. A ww_tape version bump that keeps the line is no break for its files.

  A change follows WireWeaver's evolution rules. `tests/evolution.rs` and `just api-check` check the source against the newest snapshot.

  Read more: [Definitions on track 0](docs/format.md#definitions-on-track-0). Snapshots `ww_tape/api_snapshots/`.

### ✅ TRACK-14 stored-types-stable-line

- A `TypeRef` and an `Items::WireWeaver` state their crate's wire version (`wire`).
- `Definitions` and `TapeWriter::put_item` refuse a track or a typed item of a crate on `w0` or stating none.
- `DescribeError::WireLine` names the crate, its version, the type and the rule.
- `Items::stored_type` gives the type a track's bytes are values of; a number's unit is not one.
- A reader checks a track's line with `StoredType::check_read`: another line is refused, any revision reads.
- A relay and a follower hold the definitions a tape holds as they are, unchecked.
- Lives in: `ww_tape::describe` (`StoredType`, `WireLineError`), `ww_tape::open`.
- Tested: `wire_line.rs`.
- Docs: [Typed items on a stable wire line](docs/items.md#typed-items-on-a-stable-wire-line).

### ✅ TRACK-15 tape-states-its-line

- Every tape states the wire line of its definitions in its producer record (`Producer::wire`, `ww_tape::WIRE`).
- A reader refuses a piece of a newer major line with `ReadError::WireLine` before it hands over a definition.
- `Definitions::take_items` refuses such a producer before it decodes the definitions after it.
- An older line reads, and so does a producer stating none: a tape of line 1. One of release
  0.20.0 reads by a scan: its final index, written before pages, is skipped (FMT-18, FMT-21). Its series summary blocks are
  refused by their length (SUM-4).
- Lives in: `ww_tape::describe` (`Producer::check_line`), `ww_tape::reader` (`definitions_at`), `ww_tape::open`.
- Tested: `tests.rs` (`a_tape_of_a_newer_wire_line_is_refused`); `wire_line.rs` (`a_tape_of_release_0_20_0_reads`).
- Docs: [Definitions on track 0](docs/format.md#definitions-on-track-0).
- Refs: WireWeaver's rule for stored types (`docs/evolution/versions.md`, "Calls and stored values").

### ✅ TRACK-18 order-clocks

- A clock of origin `ClockOrigin::Order` counts places in an order, such as the rows of a table, and no time.
- `ClockSpec::order` makes one. Its rate and resolution hold the fixed value 1, and any other is refused.
- `ClockDef::time_rate` and `time_resolution` give `None` for it, and for an origin the reader doesn't know.
- A clock map, an epoch link or a track of map segments that names one is refused, by a writer and by a reader.
- A series on it has its period in places: 1 for a column with a number in every row.
- State tracks, keyed or not, work on it as on any clock: groups, copies, cuts, resumes and lookups by tick.
- A reader of wire `w2.0` is not refused such a tape: it sees an unknown origin and a rate of 1.
- Lives in: `ww_tape::describe` (`ClockOrigin`, `ClockSpec`, `ClockDef`), `ww_tape::open` (`check_order`).
- Tested: `order_clock.rs`, `order_state.rs`, `old_versions.rs`; `golden/v2-w2.1-order.hex`; fuzz targets `tape-records-hostile`, `tape-reader`.
- Docs: [Order clocks](docs/format.md#order-clocks), [Rows without a time](docs/clocks.md#rows-without-a-time).
- Refs: TRACK-7 (the clock owner, on the same wire revision).

### ✅ TRACK-19 keys-as-of-a-tick

- `ChainPieces::keys_at_tick` lists every key of a keyed state track as of a tick, over the pieces of a chain. They
  may lie in one tape or several.
- `TapeReader::keys_at_tick` does so for one piece.
- Each key comes with its record's place, tick and hash from the index alone; `ChainPieces::read` reads one value.
- The answer names what it may lack (`KeysAtTick::missing`): pieces gone, damage, a head or a carry that doesn't read.
- `is_whole` trusts nothing about the clock; `is_whole_if_rising` trusts the caller that its ticks never went back.
- `known_from` gives the first tick that the pieces left after a removal answer for.
- `ChainPieces::rising` stops reading at the first piece behind a later put.
- `ChainPieces::keys_changed` lists the keys with a record between two ticks.
- `ChainPieces::check_carries` finds the stale keys that ww_tape 0.17.0 to 0.35.0 could carry; the answers mend them.
- Lives in: `ww_tape::reader::keys_tick`.
- Tested: `keys_tick.rs`, `keys_tick_model.rs` (random chains, pieces removed, sectors lost, ticks that go back);
  bench `keys_tick`.
- Docs: [Every key as of a tick](docs/state.md#keys-as-of-a-tick),
  [the rules](docs/format.md#keys-of-a-chain).
- Refs: TRACK-8, TRACK-18.

### ✅ TRACK-20 levels-tracks

- A levels track holds a bank of up to 2^20 digital signals. Each has 1 to 65,535 wires with 2, 4 or 9 levels a wire.
- Its definition has the signals' widths, types, names in a tree of scopes, names of values and ranges of wires.
- A chunk holds the level of every signal at its start, a directory, and each signal's changes in stretches.
- A signal reads alone: the changes of the others are not unpacked.
- A signal can be unknown from a tick on, with a cause: not recorded, lost, dropped.
- Summaries cover 16, 256, 4,096 and 65,536 chunks. They say each signal's changes, first and last tick, and every
  level seen. A lone X or a pulse of one tick shows at every zoom.
- A damaged segment takes the stretches in it from every signal that shares them; `LevelsReader::damage` names them.
- A damaged frame loses no change; the chunk before says the levels where it is whole and ends where this one starts.
- A chunk or summary of a bank of other signals is refused by a check of the widths and levels.
- ww_tape 0.36.0 and older skip the track; what they relist without its track is found again by the chunks' heads.
- Lives in: `ww_tape::levels`, `ww_tape::bank`, `ww_tape_codecs::levels`.
- Tested: golden file `v2-w2.2-levels.hex`; `levels::tests`, `levels.rs`; fuzz targets `tape-levels` and
  `tape-levels-hostile`; `levels_old_writer.rs` (pieces that 0.36.0 resumed and closed).
- Docs: [Digital signals](docs/tracks.md#digital-signals), [the format](docs/format.md#levels-tracks).
- Open: the mux has no levels handle. A `ChunkSender` takes levels chunks, but writes no summaries of them.
- Refs: TRACK-13 (the definition is saved data on wire `w2.2`), FMT-4.

### 🚧 TRACK-21 ended-tracks

- `PieceChain::end_tracks` and `TapeMux::end_tracks` say that tracks get no more data. The next head marks their rows.
- A later cut leaves a marked row out once every kept piece proves that it is not needed. Any doubt keeps it.
- The head keeps the numbers of rows left out as ranges, at most 4,096, so no number is given twice.
- A reader tells a track left out from one that never had records (`HeadRead::ended`).
- The same identity defined again is a new track. Until its old row is gone its data is refused.
- A chain that ends no track writes the same bytes as before. A chain that deletes no piece keeps its rows.
- ww_tape 0.37.0 and older read the data of such a chain and refuse to resume it.
- Lives in: `ww_tape::piece::{ended, marks}`, `ww_tape::writer`, `ww_tape_mux`.
- Tested: `ended_tracks.rs`.
- Docs: [Tracks that ended](docs/old_pieces.md#ended-tracks), [the format](docs/format.md#ended-tracks).
- Refs: READ-16, FMT-4.

## Writer (`WRITE`)

Writing pieces and chains, resuming them, and sinks in memory, in the crate `ww_tape`.

### ✅ WRITE-1 pieces-and-chains · `v0.5`

- A recording is cut into complete pieces by bytes (`CutPolicy`: the final index counted, the carry left out), chunks
  or age.
- The cut comes before a chunk or a call of puts, never leaves a piece empty and always makes progress, however large
  the carry.
- `PieceChain::set_cut_policy` changes the limits of a chain being written; it writes nothing and cuts nothing itself.
- Each piece names the one before by its id and content hash.
- A chain check reports gaps, broken links, an open end and a lost first piece (`ChainReport`).
- Lives in: `ww_tape::piece` (`PieceChain`, `ChainReport`).
- Tested: `chains.rs`, `pieces.rs`, `cut_progress.rs`, `cut_policy.rs`.
- Docs: [Anatomy of a piece](docs/anatomy.md), [Pieces and chains](docs/pieces.md).

### ✅ WRITE-2 resume-after-crash · `v0.5`

- A writer reopens an unclosed piece (`TapeWriter::resume_on`) and keeps every block up to the last whole one.
- The resumed piece ends with the same bytes as a write that never stopped.
- A chain resume also reads its closed pieces back, and handles a crash between a cut's close and the next piece.
- Where the sink refuses the cut, a piece whose layout has gaps goes on past the torn end, padded to a resume place.
- A closed piece whose close is lost goes on behind its whole tail; `Resumed::lost_close` names the bytes left.
  The keys stay known when the bytes lost held indexes and closes alone.
- An older end lost in the middle is gone on past where the blocks behind prove it; `Resumed::lost_ends` names each hole.
- Item numbers lost with an end are never guessed: the caller states them (`TapeWriter::accept_next_item`).
- Limit: a hole inside data that no close, index or append head points at looks like a damaged block, and names no end.
- Writers write through a sink and chains through a store of tapes (`PieceStore`), so the same code writes files and
  memory.
- Lives in: `ww_tape::writer::resume`, `ww_tape::sink`.
- Tested: `resume.rs`, `crashes.rs` cut pieces and chains at every block and at random bytes. `gap_resume.rs` crashes
  at every byte on a sink that refuses the cut. `lost_close.rs`; `lost_end.rs` loses each sector of several layouts.
  Fuzz targets `tape-resume`, `tape-lost-end`.
- Docs: [When the power fails](docs/crashes.md), [Beyond a torn block](docs/resume_cases.md).

### ✅ WRITE-3 writes-return-placement

- Each write of a chunk or a block returns the offset and length of the block it wrote.
- A chain also returns the piece the block landed in.
- Lives in: `ww_tape::writer`, `ww_tape::piece`.
- Tested: `placed.rs` reads each returned offset back.

### ✅ WRITE-4 writer-checks-by-cost

- The writer checks the head of a chunk it encodes, not the encoded bytes.
- A block the caller encoded is read once, with its CRCs checked.
- `just bench-chunks` measures what the checks cost per MiB.
- Lives in: `ww_tape::writer`.
- Tested: bench `chunks`.
- Docs: [What the writer checks](docs/writer_adds.md#what-the-writer-checks).

### ✅ WRITE-5 pieces-in-memory

- A memory sink reserves room for a whole piece, so a reader waits only for the bytes being appended.
- A closed piece can be taken out of memory, and readers holding it read on.
- The bytes lie in memory mapped outside the allocator's heap (`sink/extent.rs`), so pieces that come and go leave no
  holes in it.
- After 6 h, 512 MiB held in pieces of 1.2 MiB take 549 MiB; on glibc's heap they took 943 (eventfull's bench
  `live-stream`).
- `MemPieces::drop_front` frees a tape's oldest pieces; a chain in memory resumes after its first pieces are taken out
  (WRITE-16).
- Lives in: `ww_tape::sink::mem` (`MemSink`, `MemPieces`).
- Tested: `mem_pieces.rs`, `chain_removal.rs`; fuzz target `tape-stores`; bench `mem_reader`.
- Docs: [Reading while the writer writes](docs/live_feeds.md#reading-while-the-writer-writes).

### ✅ WRITE-6 one-file-chain-owners-hashes

- A chain writes one file per piece, or all its pieces into one file, where each session that opens the file adds a
  piece.
- A sink is the only writer of its bytes, and a second writer is refused.
- Tracks of one identity are told apart by an owner.
- A running hash per track is the same whether the track is written alone or interleaved, in one piece or many.
- Lives in: `ww_tape::piece` (`PieceTapes`), `ww_tape_fs::chain`.
- Tested: `track_hash.rs`, `chains.rs`; fuzz target `tape-resume`.
- Docs: [Writing a chain into one file](docs/pieces.md#writing-a-chain-into-one-file),
  [Track owners and hashes](docs/track_hashes.md).

### ✅ WRITE-7 append-closed-piece

- A close ends a write session, not the piece: a writer resumed on a closed piece appends after its tail and closes
  again.
- Nothing before the append moves, and each close hashes the close before it and the bytes since.
- Readers take the last close whose tail is whole and read bytes after it as an unclosed tail, never as damage.
- A resume cuts back only a torn end and refuses damage.
- Lives in: `ww_tape::writer::resume`, `ww_tape::piece` (`Close`).
- Tested: golden file `v1-append.hex`; `reclose.rs`, `appends.rs`; fuzz target `tape-reclose`.
- Docs: [Reading a growing piece](docs/growing_pieces.md), [The close in force](docs/format.md#the-close-in-force).

### ✅ WRITE-8 pieces-removed-on-purpose

- A close can name pieces of its chain that were removed on purpose, by sequence number, id and close hash.
- `TapeWriter::record_removed` appends these rows to the chain's last piece, and every later close of that piece names
  them again.
- Pieces next to each other take one row (WRITE-24).
- The chain check links over the hole (`ChainLink::Removed`) when both ends match the rows.
- Removing the piece that holds the rows means naming them again.
- Lives in: `ww_tape::writer`, `ww_tape::piece`.
- Tested: golden file `v1-removed.hex`; `removed.rs`.
- Docs: [Pieces removed on purpose](docs/old_pieces.md#pieces-removed-on-purpose).

### ✅ WRITE-16 resume-after-removed-pieces

- A chain resumes from its lowest piece at hand, so retention and a writer that restarts work together.
- A hole in the middle is walked over when the closes at hand name its pieces as removed on purpose; any other hole is
  refused.
- `PieceChain::remove` removes closed pieces in one call: it names them in the piece written, closes and syncs it
  (`TapeWriter::close_and_go_on`), then takes them out of the store.
- A store implements `PieceStore::first_from`, `remove` and `drop_front`.
- Lives in: `ww_tape::piece::writer`.
- Tested: `chain_removal.rs`; fuzz target `tape-stores`.
- Docs: [Removing pieces while the chain is written](docs/old_pieces.md#removing-pieces-while-the-chain-is-written).

### ✅ WRITE-17 groups-of-puts

- `TapeWriter::put_group` (and `PieceChain::put_group`) puts items on several state tracks as one group, and every
  reader takes all of it or none.
- The group is a run of blocks of puts marked `FLAG_WITH_NEXT`, so a crash inside it leaves a run without its last
  block.
- A scan lists such a run in `PieceInfo::dropped_runs` and none of its records; a follower hands out none of it.
- A resume drops it and names it in `Resumed::dropped_run`.
- Each of its blocks carries `FLAG_GROUP` and its first `FLAG_GROUP_START`.
- A scan and an index lookup so drop a damaged group whole and keep one that starts after damage.
- An index lookup walks each group once, however many of its records it takes.
- A chain cuts before a group, never inside it, and `GroupHandle` (`TapeMux::group`) sends one through the mux.
- A relay holds each producer's group until its last block and writes it whole; it drops none without an error.
- A group's block of definitions written twice at once is one of its blocks; the copy follows the group.
- Followers hold the places of a run's blocks, at most `RUN_BLOCKS_MAX`, not their bytes.
- Lives in: `ww_tape::writer::group_records`, `ww_tape::group_marks`, `ww_tape::reader::{runs, group_walk}`.
- Tested: `groups.rs`, `keyed_groups.rs`, `group_walk::tests`, `ww_tape_fs/tests/heap/follow.rs`; fuzz targets `tape-runs`,
  `tape-runs-hostile`.
- Docs: [Groups of puts](docs/format.md#groups-of-puts),
  [A torn group of puts](docs/resume_cases.md#a-torn-group-of-puts).

### ✅ WRITE-18 copy-track-renumbered

- `ww_tape::set_track` gives a whole, good chunk or summary block another track number and rewrites its CRCs.
- Nothing else of the block changes; a damaged block is refused and left as it was.
- A chunk's unit hash leaves the number out, so a track copied into another tape under its own number hashes the same.
- Lives in: `ww_tape::set_track`, `chunk::set_track_number`, `summary::set_track_number`.
- Tested: `chunk::tests::set_track_changes_the_number_and_the_crcs_only`, `summary::head_tests::set_track_renumbers_a_summary`.
- Docs: [Clones and subsets of a file](docs/pieces.md#clones-and-subsets-of-a-file).
- Refs: eventfull's run references copy a run's tracks between project files with it (P2555).

### ✅ WRITE-20 removal-survives-a-failed-delete

- A piece whose delete fails (a read-only directory, a busy file) leaves the chain writing; `PieceChain::remove` and
  `TapeMux::remove` answer with `PiecesLeft`: the pieces left and the store's error.
- The pieces left are `PieceChain::left`, no longer closed; every later removal deletes them first, oldest first,
  without a second row. A removal of no pieces only does that.
- A resume finds a piece left that a row names, and walks over it as over its hole.
- A chain in one file, whose front a file store can't free, writes on the same way.
- Lives in: `ww_tape::piece::writer` (`PiecesLeft`), `ww_tape_mux` (`TapeMux::remove`).
- Tested: `pieces_left.rs` (a read-only directory, across a reopen), `chain_removal.rs`
  (`a_failed_delete_is_made_again_at_the_next_removal`, `a_chain_in_one_file_writes_on_when_its_front_stays`),
  `mux.rs` (`a_mux_writes_on_when_a_piece_file_is_not_deleted`).
- Docs: [When a piece file is not deleted](docs/old_pieces.md#when-a-piece-file-is-not-deleted).

### ✅ WRITE-22 appends-keep-definitions

- A piece written on after its close holds each definition once with its copies, not once more per append.
- The writer reads from the index where the definitions before the close lie, at its first put.
- It relies on a record only after reading its block back; a damaged one is written again.
- Where the index doesn't read, it knows only the layout and the producer and puts the rest again.
- A crash in an append changes no byte: a replay after the close reads the same lists first.
- Lives in: `ww_tape::writer::recall`, `ww_tape::writer::near`.
- Tested: `reopened.rs`, `integrity.rs`, golden files `v2-appended-*.hex`.
- Docs: [Resuming a closed piece](docs/format.md#resuming-a-closed-piece).

### ✅ WRITE-23 close-left-to-the-system

- `WriterOptions::close_sync` says whether a close waits for the disk: twice (`CloseSync::Synced`, the default) or not
  at all (`CloseSync::LeftToOs`).
- The end of the process loses nothing; a power failure may lose what was written since the last sync, in any order.
- A cut and an end that is written on from always sync; the sync policy and `TapeWriter::sync` work as before.
- Lives in: `ww_tape::writer` (`CloseSync`).
- Tested: `short_closes.rs` (`a_close_left_to_the_os_syncs_nothing`, `an_end_written_on_from_is_synced`).
- Docs: [A close left to the system](docs/files.md#a-close-left-to-the-system).

### ✅ WRITE-24 one-row-per-hole

- Pieces removed next to each other are one hole, and one row of 80 bytes names it, however many pieces it holds.
- Only a close with a hole of two or more pieces has the new form (version byte 4); older releases refuse its piece.
- A chain takes at most 45,875 holes (`REMOVED_HOLES_MAX`); `PieceChain::holes` gives them, and a removal past the limit is
  refused before anything is written.
- Holes that touch are joined once their pieces are deleted.
- `PieceChain::name_removed` puts the rows into the close of the next cut; `take_deletable` hands the pieces out only after
  it, for any thread to delete. `TapeMux` has the same calls.
- A resume tells the pieces a crash left in a hole (`left`) from tapes that nothing proves to be those (`unproven`), which
  only `remove_unproven` deletes.
- Lives in: `ww_tape::piece` (`RemovedHole`, `holes`, `writer`), `ww_tape_mux`.
- Tested: golden file `v2-w2.1-holes.hex`; `holes.rs`, `holes_heap.rs` (a hole of 100 pieces after each of 1,000 kept ones; `WW_TAPE_HOLE_PIECES=1000` for 1,000,000);
  `piece::tests`; fuzz targets `tape-stores`, `tape-index-hostile`.
- Docs: [Removing pieces all the time](docs/old_pieces.md#removing-at-the-next-cut),
  [A close with holes](docs/format.md#close-with-holes).

## Writing from many threads (`MUX`)

The writing thread and its handles, in the crate `ww_tape_mux`.

### ✅ MUX-1 writing-thread-handles

- A `TapeMux` owns a chain and its definitions on a writing thread; producers on other threads send through handles.
- `ChunkSender` sends one track's chunks, `RecordsHandle` records, `RelayHandle` another producer's blocks and
  `StateHandle` puts on change.
- `TapeMux::set_cut_policy` changes when the chain cuts, for the units sent after it.
- `TapeMux::set_near_policy` changes when definitions and state items are copied (TRACK-12), for the units sent after it.
- All share one queue bounded by bytes, where each handle waits, fails with its unit back, or drops and counts.
- The writing thread does the puts, cuts, syncs, checkpoints and the close, and a failed write reaches every handle.
- A mux dropped unclosed leaves its piece unclosed, and `TapeMux::resume` goes on from it.
- After a lost end, `TapeMux::accept_next_item` states a track's next item number, and the other tracks write on
  meanwhile (WRITE-2).
- Lives in: `ww_tape_mux` (`TapeMux`, `handle`, `queue`, `thread`), `ww_tape_fs::mux`.
- Tested: `mux.rs`, `item_gap.rs`, `mux_multi.rs`, `cut_policy.rs`, `near_policy.rs`, `lost_end.rs`.
- Docs: [Writing from many threads](docs/writing_thread.md).

### ✅ MUX-2 typed-handles-encode

- `EventsHandle` (`TapeMux::events`) takes the items of one events track, `GridHandle` (`TapeMux::grid`) samples on a
  grid, each checked at the call.
- Each encodes its chunks, hashes their payload and computes the leaves of the track's summaries on its own thread.
- The writing thread joins the leaves into one summary tree per track and piece.
- A resumed mux rebuilds the trees of the torn piece from its kept chunks.
- The chain then ends with the bytes of a run without the crash.
- A tree whose piece was torn while it ended stays ended: later items go into a tree of their own.
- Lives in: `ww_tape_mux::events`, `ww_tape_mux::grid`, `ww_tape_mux::summaries`.
- Tested: `mux_handles.rs`, `split_tests.rs`, `placed.rs`, `mux_resume.rs`, `mux_trees.rs`, `series_flags.rs`; bench
  `handles`.
- Docs: [Typed handles encode on their own thread](docs/writing_thread.md#typed-handles-encode-on-their-own-thread).
- Open: a resumed chain's track starts come from the caller (`EventsOptions::first_item`), not yet from the mux.

### ✅ MUX-3 async-waits

- Every call of the mux, its handles and the followers that waits has an `_async` twin.
- Threads and tasks wait in the same line, in arrival order, and a blocking call parks its thread on the same future.
- No crate depends on an async runtime: the writing thread, or a follower's own waiting thread, wakes the task.
- A send dropped while it waits leaves the line, and a typed handle sends the chunks a dropped push completed on its
  next call.
- Lives in: `ww_tape_mux::wait`, `ww_tape_mux::queue`.
- Tested: `mux_async.rs` on tokio's two schedulers and smol.
- Docs: [Threads and tasks](docs/mux_queue.md#threads-and-tasks).
- Open: a typed handle's drop still sends blocking, so async code ends a handle with `finish_async`.

### ✅ MUX-4 own-chunks-receipts-items

- A sender from `TapeMux::summarized_chunks` takes each chunk a producer encoded with its summary leaves.
- The writing thread joins them into the track's tree, ends it at its cuts and rebuilds it after a resume.
- `ChunkSender::send_placed` gives a receipt naming the chunk's piece, offset, length and unit hash.
- `TapeMux::put_item` puts a typed item again in each piece a cut starts: every piece, or those holding a track of its
  owner.
- Carrying never cuts, and the held items are capped.
- Lives in: `ww_tape_mux::leaves`, `ww_tape_mux::placing`, `ww_tape_mux::items`.
- Tested: `mux_leaves.rs`, `mux_placing.rs`, `mux_items.rs`.
- Docs: [A producer's own chunks](docs/own_chunks.md).

### ✅ MUX-5 definitions-without-data

- `TapeMux::put_definitions` puts the definitions of tracks that may never get data, behind the units sent before:
  their clock chains, maps, bundles and their own.
- The mux puts them again in each piece a later cut starts, never cutting for them.
- A definition that lies near behind is not written again, and a track defined twice gets its copy.
- `TapeWriter::put_definitions` and `PieceChain::put_definitions` do the put in one piece or chain.
- Lives in: `ww_tape_mux::define`, `ww_tape_mux::defined`.
- Tested: `mux_definitions.rs`, `put_definitions.rs`.
- Docs: [Tracks without data](docs/own_chunks.md#tracks-without-data).
- Open: a resumed mux holds no such track until it is put again.

### ✅ MUX-6 mux-removes-pieces

- `TapeMux::remove` removes closed pieces once every unit sent before is placed, as `PieceChain::remove` does.
- Removing the oldest pieces trims the chain at its head while producers send; a refusal changes nothing.
- A follower whose next piece was trimmed before it got there goes on at the first piece file there.
- `TapeMux::with_store` calls the store on the writing thread between units, such as to label the next piece file.
- Lives in: `ww_tape_mux` (`TapeMux::remove`, `TapeMux::with_store`), `ww_tape_fs` (`follow/mod.rs`).
- Tested: `mux.rs` (`a_mux_labels_its_pieces_and_removes_its_oldest`), `follow.rs`
  (`a_follower_passes_over_a_next_piece_trimmed_before_it_got_there`).
- Docs: [Removing pieces while the chain is written](docs/old_pieces.md#removing-pieces-while-the-chain-is-written).
- Refs: eventfull's project in piece files trims its oldest pieces through it.

### ✅ MUX-7 callers-write

- `WriterOn::Caller` runs a mux without a thread of its own, for a browser page: the threads that call it write.
- A call that waits writes until its answer is there; a send into a full queue writes until its unit fits.
- `write_queued` writes the rest for a budget of time, once per frame, with one unit of overrun at most.
- It is the default on `wasm32-unknown-unknown`; everywhere else the writing thread stays the default.
- `ww_tape` and `ww_tape_mux` read the page's clock there, and a session's tag the page's random source.
- Lives in: `ww_tape_mux` (`caller.rs`, `thread.rs`, `wait.rs`), `ww_tape` (`clock.rs`, `session.rs`).
- Tested: `mux_caller.rs` (the bytes of a writing thread, a full queue, the budget, latency, a drop).
- Docs: [A browser page has no threads](docs/mux_queue.md#a-browser-page-has-no-threads).

### ✅ MUX-8 summary-block-size

- `TapeMux::set_summary_block_bytes` sets how large the summary blocks of a track are, for its trees started later.
- Without it the blocks have the builders' sizes, 2,048 bytes for a series and 4,096 for events.
- `SummaryBlockBytes` has a size for level 0 and one for the levels above.
- `set_max_block_bytes_by_level` sets both on a builder alone: `SeriesSummaries`, `SeriesTree`, `EventTree`.
- Larger blocks make fewer index entries, which the writer holds until the piece ends. Nearly all are of level 0.
- A level is there for a reader once its first block is full, so small blocks above level 0 show a zoomed-out view sooner.
- A tree a resume rebuilds goes on with as many nodes per block as the blocks the piece kept, whatever size is asked for.
- Each item so stays in one node per level. Other trees, and those of the next piece, have the size asked for.
- Lives in: `ww_tape_mux` (`TapeMux::set_summary_block_bytes`, `kept`), `ww_tape_summary` (`set_block_nodes`).
- Tested: `mux_trees.rs` (small and large blocks, one size and two, stopped at every block boundary, both layouts),
  `split_tests.rs` (`each_level_has_the_blocks_of_its_own_size`).
- Docs: [The size of a summary block](docs/own_chunks.md#the-size-of-a-summary-block).

## Reader (`READ`)

Reading by position, checks and hashes, hostile bytes and live chains, in the crates `ww_tape` and `ww_tape_fs`.

### ✅ READ-1 positional-reader · `v0.5`

- The reader reads at offsets from any byte source: memory, a file or HTTP range requests in a browser.
- It finds pieces from their tails with one small read per piece, and opens an unclosed piece from its newest
  checkpoint.
- It needs no file system and no threads, and builds for wasm32 (`just check`).
- Lives in: `ww_tape::reader` (`TapeReader`, `OpenOptions`), `ByteSource`.
- Tested: `reader.rs`, `tails.rs`; fuzz targets `tape-index`, `tape-reader`.
- Docs: [Reading a tape](docs/reading.md).

### ✅ READ-2 no-panic-hostile-bytes · `v0.5`

- Every reader takes damaged or hostile bytes without a panic, an overflow or an unbounded allocation.
- A number read from a block is a `FromFile<T>` and reaches a length or a loop only through a named cap.
- The crate docs list the caps in one table.
- Clippy's panic-class lints are denied, and each exception names its invariant.
- Every decoder has a fuzz target that builds valid blocks with hostile fields, and their seeds replay in `just test`.
- Lives in: `ww_tape_codecs::from_file`, `ww_tape_fuzz` (`hostile`, `seeds`).
- Tested: the `*-hostile` fuzz targets; `crafted.rs`.
- Docs: [What the checks cannot do](docs/damaged_pieces.md#what-the-checks-cannot-do).

### ✅ READ-3 range-hashes-from-index

- A range hash folds each chunk by the hash its index entry states, without reading the chunk.
- It is the writer's statement until a content check proves it.
- The content check replays the piece and compares each index entry with its block and each close row with its track.
- Lives in: `ww_tape::reader` (`RangeHash`), `ww_tape::reader::verify`.
- Tested: `range_hash.rs`, `checks.rs`; fuzz target `tape-index`.
- Docs: [Folding from the index](docs/track_hashes.md#folding-from-the-index).

### ✅ READ-4 index-entries-checked

- A piece's index entries are sorted by offset.
- Entries that name one block twice or overlap are refused wherever they came from.
- A final index out of order is refused when it is read, so every call that gives entries agrees.
- Lives in: `ww_tape::index`.
- Tested: `index::tests`, `order.rs`; fuzz target `tape-index-hostile`.
- Docs: [Finding blocks through the index](docs/reading.md#finding-blocks-through-the-index).

### ✅ READ-5 typed-numbers-api

- Track and clock numbers, keys and ids are types of their own: `TrackNum`, `ClockNum`, `TrackKey`, `TrackId` and
  `ClockKey`.
- Each is exactly a `UNib32` or a `u64` on the wire.
- An item's number on its track is an `ItemNum`, and a set of relations is a `RelationSet`.
- Byte sizes in options and limits are exact_units `Bytes<T>`, and counts there are `Count<_, u64>`.
- Offsets, seqs and plain counters stay bare, and a number read from a file stays a `FromFile<T>` (READ-2).
- Lives in: `ww_tape::numbers`.
- Docs: the crate docs of `ww_tape`.

### ✅ READ-6 live-chain-followers

- `ww_tape_fs::follow::ChainFollower` reads a chain while another process writes it, piece after piece, and hands
  out only blocks that check.
- A torn end is read again once a resume has cut it back; a block the resume took back is never handed out.
- `TrackFollower` decodes one track and reports item-number gaps as lost items.
- `ChainFollower::track_of` follows one owner's track in a chain several owners write.
- `ChainFollower::wake` hands out a `FollowWake`, a watch a thread waits on without holding the follower.
- A follower makes its own watch at its first wait: one only read with `try_next` holds no inotify instance.
- `ChainFollower::from_checkpoint` starts right after a piece's newest checkpoint (`FollowFrom`), holding the
  definitions in force there.
- `FollowFrom::after_close` starts a follower of a one-file chain right after a closed piece.
- Started from a `FollowFrom`, it first checks that the file holds the recording the reader read.
- A read error of any kind costs no block. An error about one block is told once, and so is a piece removed while it is
  read (`FollowError::Removed`).
- An error that ends the chain is told once; `ChainFollower::ended` keeps the reason.
- A look reads about 1 MiB of blocks ahead, so the memory of a follower doesn't grow with the file.
- `TimeMerge` merges chains by time, and `TapeMux::watch` (`ProgressWatch`) shows readers in the writer's process what
  is written and synced.
- Lives in: `ww_tape_fs::follow`, `ww_tape_mux::progress`.
- Tested: `follow.rs` (a writer process killed and resumed, a follower from a checkpoint), `progress.rs`,
  `ww_tape_fs/tests/heap/follow.rs`; `follow_faults.rs` fails each read and swaps the file at each operation. Fuzz target
  `tape-follow-faults`. Measured by `just bench-follow`.
- Docs: [Following a chain while it is written](docs/growing_pieces.md#following-a-chain-while-it-is-written).

### ✅ READ-7 mapped-reads-in-place

- `ww_tape_fs::mapped::MappedTape` maps a file and hands out an item's payload as a slice of the mapping, with a hold
  that keeps the mapping alive.
- Reading items allocates nothing.
- Each payload segment's CRC is checked once per tape (`Chunk::segment_crc`); a bad one is refused by its file, chunk
  and number.
- Only sealed bytes are mapped, those a resume never cuts.
- A refresh sees chunks appended since, and refuses a file cut, replaced or rewritten (a seal).
- On Unix through `mmap`, on Windows through a view of a section of the sealed bytes; a seal in place works under a
  mapping on both.
- On Windows a resume can't cut a mapped file. It goes on past the torn end where the layout has gaps (WRITE-2).
  Otherwise it waits until no reader maps the file (`FsError::Mapped`).
- Lives in: `ww_tape_fs::mapped`.
- Tested: `mapped.rs`, `ww_tape_fs/tests/heap/mapped.rs`.
- Docs: [Reading items where they lie](docs/reading.md#reading-items-where-they-lie),
  [Mapped reads](docs/format.md#mapped-reads).
- Open: a refresh reads the unclosed piece again from its newest checkpoint.

### ✅ READ-8 pieces-without-entries

- `PieceInfo::without_entries` gives a piece as found without the index entries its scan or checkpoints gave, and
  copies none of them.
- A scanned piece's entries are most of what its `PieceInfo` holds.
- A caller that keeps the entries elsewhere keeps the lean copy, as eventfull's run readers keep their project file's
  pieces.
- Lives in: `ww_tape::reader` (`PieceInfo`).
- Tested: `reader::tests::a_piece_without_its_entries_keeps_the_rest`.

### ✅ READ-9 chunk-columns-from-prefix

- A reader that needs only some columns of a chunk fetches the block's first bytes and reads them alone.
- An events chunk's times so read without its payloads.
- `prefix_len` gives how many bytes: the head, then the payload up to the segment holding the last byte the columns
  need.
- `Chunk::read_prefix` checks the head and each segment the prefix holds against its CRC, and gives the columns it
  holds whole; the others are absent.
- A prefix cut inside a segment asks for the bytes up to its end; a bad segment is `BlockError::BadSegment`.
- A prefix holding the whole block is checked as `Block::read` checks it.
- A writer that puts the time columns first, as eventfull's does, lets a times read take the head and the first
  segment.
- Lives in: `ww_tape::chunk`.
- Tested: `chunk::tests::a_prefix_reads_the_time_columns_alone`, `a_torn_or_corrupt_prefix_is_refused`; fuzz target
  `tape-chunk` reads a prefix of every input.

### ✅ READ-10 carried-tapes-recover

- An unclosed piece whose items carry whole tapes recovers from its own newest checkpoint.
- An index block found by its magic counts only when the piece start it names is a start of this tape.
- Such a start is the front, the end of a closed piece found by its tail, or a place no good block runs across.
- A carried tape's final index, close and tail are an item's bytes.
- No piece appears inside the carrying block, and the piece keeps its head and definitions.
- A carrying block cut off by a crash isn't good, so the piece is kept up to it.
- A resume then refuses where the bytes it would cut off hold block starts.
- Lives in: `ww_tape::reader` (`TapeReader::open`, `INDEX_STARTS_MAX`, `AROUND_CHECKS_MAX`).
- Tested: `embedded.rs`; seeds `fix-2ca1992a3309-carried-tape*` of `tape-reader` and `tape-index`.
- Docs: [How a reader finds the end](docs/crashes.md#how-a-reader-finds-the-end).

### ✅ READ-12 lazy-piece-open

- An open by tails reads 3 blocks of a closed piece: its tail, the close it names, and its first block's header.
- That header decides whether the piece follows an append head, as reading the whole block did: only an append head
  is read whole.
- A piece head whose piece the close names waits until a read needs it (`TapeReader::head`), and is kept.
- A lookup, `summary`, `chain` and `verify` read it then; a head of an integrity level this build refuses still
  refuses every lookup.
- A piece's final index heads are kept once read, up to 1 MiB: later pages, stretches and entries read none.
- Lives in: `ww_tape::reader` (`TapeReader::head`, `HeadRead`).
- Tested: `open_reads.rs` counts the reads of an open, the first head reads, the lookups after and a final index
  head read once.
- Docs: [Reading](docs/reading.md), [Reading by position](docs/format.md#reading-by-position).

### ✅ READ-14 remote-file-source

- `ww_tape_remote::RemoteFile` is a `ByteSource` over a file of another machine, through a `Transport` the application
  implements: list, wait for a change, fetch a range. The crate names no network and no async runtime.
- `Reading::Wait` fetches what is not here and waits up to a deadline; it goes on trying while the link is down.
- `Reading::Present` never waits for the transport: it gives `NotHere` with the range and asks in the background.
- Bytes that come between a look and its ask are read at once: none is fetched twice, and no `NotHere` is left without news.
- What a `View` shows now goes first, neighbours go in one request, and what nobody wants any more is not fetched.
- `RemoteFile::ask_ranges` fetches exactly the places named, many in one request where `Transport::ranges_max` says so.
- The default is one range a request: near ones are joined, so there are no more requests than for whole blocks.
- An answer is checked for the number of ranges and the length of each before a byte is kept.
- `RemoteFile::is_here` says whether bytes are here, and asks for nothing.
- `RemoteStats::awaited` is what is asked for now and has not come yet, each byte once.
- `check_ranges` is the home's check of a request: at most 1024 ranges, 4 MiB, in order, inside the final length.
- A new length is shown once its bytes are here, and only the new bytes are fetched.
- A replaced file is a new `Generation`; the old one reads on as far as it is here.
- A `RemoteFolder` opens while the other machine is not reached, from the list of files kept in the cache.
- What was read before still reads then, at the length up to which it was read.
- Lives in: `ww_tape_remote`.
- Tested: `ww_tape_tests/tests/it/remote/` (`reads.rs`, `ranges.rs`, `growth.rs`, `offline.rs`, `between.rs`, `book.rs`), over a home in memory.
- Docs: [Tapes on another machine](docs/remote.md).

### ✅ READ-15 follow-and-map-remote

- `ChainFollower` reads a chain through the trait `ChainFiles`; `LocalChain`, the file system, is the default.
- `ww_tape_remote::RemoteChain` is a chain of another machine: a directory of pieces or one file, woken by what comes.
- A file replaced while it is followed (a resume, a seal) is read on when it still holds what was read.
- Three blocks prove that: the last one, one of the newest of data and the piece's head. After a seal, those with
  hashes may differ.
- A start from a reader's point takes the block of data by the hash in its index entry, where it has one.
- Else the follower says `FollowError::Replaced`, once.
- Bytes on their way are waited for and lose no block, those held back for a later one included.
- `MappedTape` maps any `MapSource` and asks it for a range before it touches the pages; a `RemoteFile` maps its file
  in the cache.
- A part not here is waited for or told as `NotHere`, and never remembered as damage.
- A part the cache doesn't keep is copied from memory; an item held keeps its file in the cache.
- Lives in: `ww_tape_fs::follow`, `ww_tape_fs::mapped`, `ww_tape_remote`.
- Tested: `follow_files.rs`, `ww_tape_tests/tests/it/remote/` (`follow.rs`, `mapped.rs`, `book.rs`).
- Docs: [Following it](docs/remote.md#following-it), [Items in place](docs/remote.md#items-in-place).

### ✅ READ-16 long-heads-open-fast

- A question about a piece's head rows walks the piece's carry once, whatever the number of rows.
- The walk goes on from where it stopped, reads no block past the place asked about, and is dropped with the answer.
- So a piece that is still written is walked again by the next question, and no end goes stale.
- A chain's resume walks the carry once for all its keyed tracks.
- It reads a block that holds the newest items of many state tracks once, not once per track.
- It finds the owner of each listed chunk's track by its number, not by a search of the close's rows.
- Lives in: `ww_tape::reader` (`carry`, `state`), `ww_tape::piece::writer`.
- Tested: `reader::carry::tests` against a walk per row, on whole, torn, damaged and headless pieces, and the reads
  for 5,000 rows; `states_looked_up_together_keep_a_budget_each`.
- Open: a resume reads the head of the final index again for each keyed track, so its time grows with their square.
- Refs: TRACK-5, TRACK-8, WRITE-2.

## Files and locks (`FS`)

Everything that names a path, in the crate `ww_tape_fs`.

### ✅ READ-13 walk-past-a-lost-index

- `TapeReader::walk_piece` takes a closed piece by its blocks when its final index doesn't read.
- The piece then ends at the first bytes that are no block, with the last close whole before them.
- For a piece that lost a page of its last append at a power failure (WRITE-23), or to damage.
- Lives in: `ww_tape::reader`.
- Tested: `short_closes.rs` (`a_walked_piece_holds_what_lies_before_a_hole`).

### ✅ FS-1 files-sinks-locks · `v0.5`

- A new file is created exclusively under its final name, then the file and its directory are synced.
- A sync policy syncs data by block count or time; a failed write or sync ends the file without a retry.
- A file sink holds the kernel's lock on its open file, so a second writer is refused and a crash leaves nothing
  behind. A child started meanwhile keeps no lock once the sink is dropped.
- A file on a network or user-space file system gets a typed warning (`FsWarning`), and writing goes on.
- Lives in: `ww_tape_fs::sink` (`FileSink`, `FilePieces`, `FileSource`), `ww_tape_fs::lock`, `ww_tape_fs::writer`,
  `ww_tape_fs::chain`.
- Tested: `files.rs`, `durable.rs`, `lock.rs`.
- Docs: [Files and syncing](docs/files.md), [Writing a file durably](docs/format.md#writing-a-file-durably).

### ✅ FS-2 parallel-verify-range-hash

- Each piece's `verify` or `range_hash` is independent of every other piece's.
- `verify_each` and `range_hash_each` check many piece files one piece at a time.
- `verify_each_parallel` and `range_hash_each_parallel` check the same pieces over rayon's thread pool, behind the
  cargo feature `parallel`, with the same results in the same order.
- Pieces in parallel beat one piece at a time and BLAKE3's own multithreaded hashing of one piece.
- Lives in: `ww_tape_fs::check`.
- Tested: `check_parallel.rs`; bench `archive_parallel`.
- Docs: [Checking many pieces at once](docs/check_pieces.md).

### ✅ FS-4 piece-file-labels

- A piece file is named by its seq and a label the caller gives with the cut: `00000042-2026-12-12.wwt`, such as the
  day it holds.
- `FilePieces::set_next_label` names the next piece created, once; `PieceChain::store_mut` reaches it between cuts.
- The seq is read from the name's prefix; a name without a label reads as before, and a chain may hold both.
- A resume, a removal, `ChainFollower` and `piece_files` (seq, label, path of each file) find a piece by its seq.
- A label that is empty, past `label_bytes_max` (default `LABEL_BYTES_MAX_DEFAULT`), or holds a path separator or
  another character a file name can't is `FsError::Label`.
- Lives in: `ww_tape_fs::{FilePieces, chain::piece_files, chain::check_label}`, `ww_tape::PieceChain::store_mut`.
- Tested: `piece_labels.rs`.
- Refs: logweaver's pieces per day (CAP-22), eventfull's piece files.

### ✅ FS-6 block-cache-on-disk

- `ww_tape_remote::BlockCache` keeps blocks of 256 KiB in a sparse file per file and generation. A side file
  holds a BLAKE3 hash and a length per block.
- A block is here only where its hash says so. After a crash between the two files, a cut or a changed byte it is
  fetched again, never read as zeros.
- Exact ranges lie in the same sparse file, each with a hash in a third file, `ranges`; 65,536 of a file at most.
- A range never marks its block as kept, so a version without ranges fetches the block and reads no hole.
- One limit per directory counts the blocks and ranges kept. The file used longest ago goes first, a replaced one before it, and an
  open one never.
- Several processes share a directory: one keeps the blocks of a file, the others read what is there.
- `ww_tape_fs::positional` holds the reads and writes at an offset that the cache shares with `FileSink`.
- Lives in: `ww_tape_remote::cache`, `ww_tape_fs::positional`.
- Tested: `ww_tape_tests/tests/it/remote/` (`cache.rs`, `ranges.rs`, `crashes.rs`, `eviction.rs`).
- Docs: [What is on the disk](docs/remote.md#what-is-on-the-disk).
- Open: on Windows the block file is not marked sparse, so it may take more disk than the limit.

## Codecs (`CODEC`)

Column codecs with no notion of a block, in the crate `ww_tape_codecs`.

### ✅ CODEC-1 sample-codecs · `v0.5`

- A sample column holds one element type, such as `I16`, `F32` or `ComplexI16`, in one or more channels.
- Any range of samples decodes in place.
- Raw device formats are stored as sent, big-endian or packed in 10, 12 or 24 bits, and converted on read.
- Integers code as deltas, bit-packed in groups of 128, so damage costs only its groups.
- Lives in: `ww_tape_codecs::samples`, `ww_tape_codecs::bitpack`.
- Tested: golden file `v1-samples.hex`; `sample_codecs.rs`; fuzz targets `tape-samples`, `tape-samples-hostile`.
- Docs: [Sample codecs](docs/format.md#sample-codecs).

### ✅ CODEC-2 event-times · `v0.5`

- An event's start is implicit, from a period, or from a linear fit per group of 128 with bit-packed residuals.
- Its end is absent, the next start, or a packed duration.
- Times are searched and read in place, and a damaged column marks only the bad groups' items as suspect.
- The bit-pack kernels have AVX-512, AVX2 and NEON paths, each checked against the scalar one.
- A column of starts, durations, flags or payload lengths takes 2 allocations, none per group.
- Lives in: `ww_tape_codecs::times`, `ww_tape_codecs::bitpack`.
- Tested: golden file `v1-times.hex`; heap test `ww_tape_codecs/tests/heap`; fuzz targets `tape-times`,
  `tape-times-hostile`; bench `event_times`.
- Docs: [Event times](docs/columns.md#event-times).

### ✅ CODEC-3 payloads · `v0.5`

- Item payloads are a column of bit-packed lengths and a column of bytes, stored raw or as lz4.
- The writer picks the codec per track: by default whichever is smaller, raw always for payloads that don't compress,
  or a named codec (`PayloadCodec`).
- A later codec is a new entry in a registry, never a format break.
- A damaged column is salvaged group by group, and only a bad group's items are marked.
- Lives in: `ww_tape_codecs::lengths`, `ww_tape_codecs::lz4`, `ww_tape::payloads`.
- Tested: golden file `v1-payloads.hex`; `payload_check.rs`; fuzz targets `tape-payloads`, `tape-payloads-hostile`.
- Docs: [Payloads](docs/columns.md#payloads), [Adding a codec](docs/format.md#adding-a-payload-codec).

### ✅ CODEC-4 alp-floats · `v0.5`

- ALP codes floats that began as decimals as bit-packed integers, after Afroozeh, Kuffó and Boncz (SIGMOD 2024).
- Other floats are coded by their front bits.
- The codec is lossless, a group never takes more than 7 bytes over raw, and the same input gives the same bytes on
  every platform.
- Fixed point stays smaller than any float codec measured.
- Lives in: `ww_tape_codecs::samples`.
- Tested: fuzz target `tape-samples`; `ww_tape_codecs_benchmarks`.
- Docs: [Samples: fixed point first](docs/sizes.md#samples-fixed-point-first).

### ✅ CODEC-5 crc32c-hardware

- Every block kind checks its CRC-32C with one table, or with the CPU's CRC instruction where there is one.
- The ARMv8 path runs in CI.
- Lives in: `ww_tape_codecs::crc32c`.
- Tested: tests check every kernel against the table.
- Docs: [Checks at three levels](docs/damage.md#checks-at-three-levels).

### 💡 CODEC-6 vector-sample-encoders

- `DELTA` and the packed codecs encode through a scalar 64-bit path, while their decoders have vector kernels.
- On one core the encoder limits the writer: on x86-64 the codec takes more time than writing the chunk.
- Vector kernels for 16-bit values would lift that limit; the bytes must stay the same.
- Lives in: `ww_tape_codecs::bitpack` (decoders only: `avx2`, `neon`).
- Tested: bench `rf_core`.
- Docs: [How fast a radio capture records](docs/sizes.md#how-fast-a-radio-capture-records).

## Summaries (`SUM`)

Summary blocks, nodes and kernels, in the crates `ww_tape_summary` and `ww_tape_codecs`.

### ✅ SUM-1 summary-blocks · `v0.5`

- A summary block stores one level of a track's summary tree.
- Nodes run over item numbers, so the nodes of different pieces line up.
- An event tree (`EventTree`) holds the first and last tick, flags and latest end per node.
- A series summary (`SeriesSummaries`) holds minimum, maximum, sums and counts per channel (`ChannelStats`).
- Every statistic merges in item order to the bits the writer stores.
- A node merges into its parent in place; only a change of scale copies a node's channels.
- Only a parent's first child is copied, to start the parent.
- Lives in: `ww_tape_summary` (`tree`, `series`, `nodes`), `ww_tape::summary`.
- Tested: golden file `v1-summary.hex`; `ww_tape_summary` tests; heap tests `tests/heap/series.rs`; fuzz targets
  `tape-summary`, `tape-summary-hostile`.
- Docs: [Summaries](docs/summaries.md).

### ✅ SUM-2 summaries-across-scales · `v0.5`

- A node holding samples of two scales keeps them at their common scale, so minimum and maximum stay exact.
- A value past its type, or a scale that is not a ratio of integers, is a typed error rather than a silent mix.
- Lives in: `ww_tape_summary::series`.
- Tested: `ww_tape_summary` tests.
- Docs: [How nodes merge](docs/summaries.md#how-nodes-merge).

### ✅ SUM-3 summary-kernels-one-pass · `v0.5`

- A batch of samples is summarised in one pass, fast enough to keep up with ingest.
- Any order of addition gives the same result.
- Kernels for AVX2 and AVX-512 are picked at run time and checked against the scalar model.
- Lives in: `ww_tape_codecs::kernel`.
- Tested: `kernel_tests`; bench `summaries`.
- Docs: [Summaries](docs/sizes.md#how-fast-summaries-keep-up).

### ✅ SUM-4 minmax-element-width

- A series node keeps its minimum and maximum at the width of the block's element: 1, 2, 4 or 8 bytes a component
  (`min_max_width`).
- The block's element is the summary element. A block whose node, at the block's scale, holds a minimum or maximum
  past it states the 64-bit element of its kind instead (`widened`).
- A `ComplexI16` node so spends 8 bytes on them instead of 32.
- Batches are sized for the widened node, so a block never passes its size.
- The block version stays 1. A block of an element below 8 bytes changed its length: readers before this one refuse it
  by its length, and this one refuses theirs.
- Lives in: `ww_tape::summary` (`min_max_width`, `widened`), `ww_tape_summary` (`series`, `nodes`).
- Tested: `tests.rs` (`min_max_take_the_element_width_or_widen`, the golden); `wire_line.rs`.

### ✅ SUM-5 bit-summaries-digital-rows

- A series of `Bool` samples keeps bit summaries (`BitStats`) per channel and node.
- A node holds its first and last value, its true samples, its transitions and where the first and last lie.
- `BitStats::state` says whether a node was all false, all true or mixed, and nodes merge in item order.
- A track declares them with a base shift alone; statistics or a clip range of bits are refused.
- Summary blocks of tree 3 hold them, with no scale. Counts and edges take 1, 2, 4 or 8 bytes by the node shift.
- A flag at 1 kHz for 60 s takes 5,974 bytes of bit summaries at 64 samples a node. The statistics of a `u8` take
  33,528, and the packed samples 7,500.
- `SeriesSummaries::<bool>`, `GridHandle<bool>` and a sender's `sample_leaves::<bool>` build them, and a resumed mux
  rebuilds them from the chunks.
- Lives in: `ww_tape_summary` (`bits`, `series`, `nodes`), `ww_tape::summary` (`Tree::Bits`, `BitFields`).
- Tested: golden file `v1-bit-summary.hex`; `bits_tests`, `head_tests`; `mux_bits.rs`; fuzz targets `tape-summary`,
  `tape-summary-hostile`.
- Docs: [Summary nodes](docs/format.md#summary-nodes), [Summaries](docs/summaries.md#a-tree-over-item-numbers).
- Release 0.20.0 reports a tape holding bit summary blocks as damaged; tapes without them it reads.
- Open: a reader's bound on raw samples per read is its own; eventfull's digital lane reads samples, not these nodes.

## Book (`BOOK`)

The pages in `docs/`.

### ✅ BOOK-1 book-own-site

- The pages build as a Zensical site of their own (`zensical.toml`), and a broken link or anchor fails
  `just book-check` in CI.
- The book links the WireWeaver and logring books and includes neither.
- It is published from main to https://tape.vhrd.tech/ once CI passes.
- Lives in: `docs/`, `.github/workflows/book.yml`.
- Tested: `just book-check`; `doc_links.rs` checks the links from the repository's own Markdown.
- Docs: [Tapes](docs/index.md).

### 🚧 BOOK-2 book-teaches-format

- The book runs in parts by reading level (BOOK-8): a first tape, then building, writing, reading and damage, then
  options and internals.
- Glossary terms and code links carry a card on hover, and a stale name fails `just book-check`.
- The pages' `rust` blocks are sections of tests that run, their figures are drawn from real blocks, and their numbers
  come from bench reports.
- A format reference with numbered sections holds the detail.
- Lives in: `docs/`, `docs/glossary.toml`, `ww_tape_figures`, `ww_tape_book_outputs`.
- Tested: `book_pages.rs`, `book.rs`; `just book-check`.
- Docs: [For writers](docs/writers.md), [Glossary](docs/glossary.md).
- Open: tested code in the guide chapters still without (`aligned.md`, `damage.md`, `damaged_pieces.md`,
  `integrity.md`).
- Open: screenshots of autorange and damage once eventfull draws them.

### ✅ BOOK-5 fields-images-over-time

- A chapter explains grid tracks: fixed axes, tiles and the box query.
- It covers the time pyramid of a region and the space overviews, with the level a viewer picks, and shows where
  per-tile overviews end.
- Two cases run in tests: `example_thermal`, a plate of sensors, and `example_images`, an image sequence in three tile
  sizes.
- Every number on the page comes from their runs.
- Lives in: `docs/grids.md`, `examples/example_thermal`, `examples/example_images`.
- Tested: `thermal.rs`, `images.rs`.
- Docs: [Fields and images over time](docs/grids.md), [example_thermal](examples/example_thermal/README.md),
  [example_images](examples/example_images/README.md).

### ✅ BOOK-6 book-kit-own-repo

- The book kit, `vhrd_zensical`, lives in a repository of its own and replaces spirit_level's book extension.
- `vz prep` writes the code index, the cards and the footer stamp (`just book-refs`).
- The lexers are `vz-console` and `vz-rust`.
- The long forms of `abbreviation-first-use` live in `docs/abbreviations.toml`, read by the kit.
- Lives in: `justfile` (`kit`), `zensical.toml`, `docs/abbreviations.toml`.
- Refs: BOOK-7 (where the kit comes from).

### ✅ BOOK-7 book-kit-pypi

- The justfile pins `vhrd-zensical[zensical]` at one version from PyPI, not a git tag.
- `just book-check` installs a wheel and compiles nothing.
- Lives in: `justfile` (`kit`).
- Docs: [For writers](docs/writers.md).

### ✅ BOOK-8 book-parts-reading-level

- The book runs Introduction, Basic, Advanced and Nomicon, then the Reference and Articles shelves.
- Each part opens with a landing page.
- `vz check` keeps the order from `book_checks.toml` in `just test` and `just book-check`: no step down a level, a
  level on every page, no bare `rust` fence, no stale generated file.
- Every `rust` block includes a section of a test that runs.
- Tests write every program output a page shows into `docs/generated/` (`ww_tape_book_outputs`, `just book-outputs`).
- The pages meet spl's reading lints, apart from a snippet include that spl counts as prose.
- The format reference shows each byte layout as a table, which a test holds to the module docs.
- Lives in: `book_checks.toml`, `zensical.toml`, `docs/generated/`, `ww_tape_book_outputs`.
- Tested: `book_pages.rs`, `book.rs`; `just book-check`.
- Docs: [For writers](docs/writers.md).

### ✅ BOOK-9 book-reading-pages

- The reading chapter reads a track through lists, pages and rows: `track_pages`, `list_pages` and `page_entries`.
- It reads one summary level from its own list and takes group facts from page rows.
- It builds the series timeline from stretches and looks up state by tick.
- Its numbers come from `example_drive`'s `paged` steps, written to `docs/generated/paged.txt`.
- Lives in: `docs/reading.md`, `docs/index_pages.md`, `docs/figures/seek.svg`, `examples/example_drive/src/paged.rs`.
- Tested: `book_output_part_iv_finds_the_fault_and_prints_what_the_chapters_quote`; `just book-check`.
- Refs: FMT-18, FMT-19, FMT-22, FMT-23, FMT-24.

## Example and cases (`EX`)

The book's running example and its other cases: `example_drive`, `example_rf`, `example_ethernet`,
`example_wideband`, `example_settings`, `example_thermal` and `example_images`, with what they share in
`example_capture`.

### ✅ EX-1 drive-hour-as-code

- `example_drive` records the drive motor controller's hour: log lines, mode, CAN frames, phase current with
  summaries and temperature, in a chain of pieces.
- `Drive::scaled` shrinks the data and the byte policies for figures.
- A crash at any byte resumes to the bytes of the run without it.
- The RF capture (`example_rf`) records ComplexI16 IQ at 20 MS/s as the book's case for high rates.
- `cargo run -p example_drive` prints the story's numbers, and the tests pin them.
- Lives in: `examples/example_drive`, `examples/example_rf`.
- Tested: `story.rs`, `damage.rs`, `rf.rs`; benches `drive`, `rf_core`, `rf_chain`.
- Docs: [example_drive](examples/example_drive/README.md), [example_rf](examples/example_rf/README.md).

### ✅ EX-2 ethernet-wideband-cases

- `example_ethernet` records a protocol analyser on both directions of a 10 Gbps link: frames as raw-bytes events,
  decoded headers as tracks related to their frames.
- `example_wideband` records a 1 GS/s receiver in channels, each a series track with its own producer thread, over
  several muxes and chains.
- `just bench-ethernet` and `just bench-wideband` measure how much of the link and the band one PC keeps.
- Lives in: `examples/example_ethernet`, `examples/example_wideband`.
- Tested: `ethernet.rs`, `wideband.rs`.
- Docs: [Keeping what matters of a 10 Gbps link](docs/protocol_analyser.md),
  [Keeping the bursts of a fast band](docs/wideband.md).

### ✅ EX-3 example-through-mux

- `Drive::record` writes through a `TapeMux` from one thread in the story's fixed order, so the placement is the same
  every run.
- Each source uses the handle that fits it, and `Crashed::resume` resumes the mux to the bytes of the whole run.
- The book's writer code comes from this path, and `example_drive::handles::record` runs one thread per source.
- Lives in: `examples/example_drive` (`handles`).
- Tested: `handles.rs`.
- Docs: [The drive with one thread per source](docs/writing_thread.md#the-drive-with-one-thread-per-source).

### ✅ EX-4 capture-memory-keep

- `example_capture::window` runs a capture into chains of pieces in memory, each written by a mux of its own.
- An analyser on a thread per chain reads each piece as it closes.
- The pieces it keeps, with their neighbours, are copied to a store of their own; the rest leave memory unwritten.
- `example_ethernet::ram` captures the 10 Gbps link in a chain per port and keeps the pieces around each TCP reset.
- It writes the resets it finds to a results chain.
- `example_wideband::ram` captures a 250 MS/s receiver and keeps the pieces around each burst, found by energy
  detection on the summary nodes alone.
- `just bench-ethernet` and `just bench-wideband` measure the capture's pace, the triage's speed and the bytes kept.
- Lives in: `examples/example_capture` (`window`), `examples/example_ethernet` (`ram`), `examples/example_wideband`
  (`ram`).
- Tested: `window.rs`, `ethernet_ram.rs`, `wideband_ram.rs`.
- Docs: [Keeping what matters of a 10 Gbps link](docs/protocol_analyser.md),
  [Keeping the bursts of a fast band](docs/wideband.md).

### ✅ EX-5 crate-per-case

- Each case is a crate of its own: `example_drive`, `example_rf`, `example_ethernet`, `example_wideband`,
  `example_settings`, `example_thermal` and `example_images`.
- What they share, the memory window and the RF signal, is in `example_capture`, so no case depends on another.
- `window::start` and each capture case's `start` return a running pipeline.
- It hands out its memory window, the pieces in memory and each mux's watch, so a viewer follows it live.
- Each capture case has a headless binary whose `main` reads like a block diagram of its threads.
- Lives in: `examples/`.
- Tested: `window.rs`.
- Docs: [The pipeline](docs/protocol_analyser.md#the-pipeline), [example_capture](examples/example_capture/README.md).

### ✅ EX-6 payload-compression-measured

- `example_ethernet` records its `frames` payloads raw, as its payloads are random like encrypted traffic.
- `Link::payload(PayloadMix::Plain)` makes a synthetic plaintext mix whose payloads compress.
- `just bench-ethernet` measures both mixes with `PayloadCodec` Raw and Auto: the bytes kept and the CPU time a frame
  takes.
- `just bench-wideband` measures the bytes and CPU time a sample takes under each sample codec.
- Lives in: `examples/example_ethernet`, `examples/example_wideband`.
- Tested: `ethernet.rs`.
- Docs: [Keeping what matters of a 10 Gbps link](docs/protocol_analyser.md),
  [Keeping the bursts of a fast band](docs/wideband.md).

### 🚧 EX-8 rayon-case-triage

- `example_ethernet`'s triage decodes the chunks of a closed piece on a rayon pool.
- `RamCapture::triage_threads` sets its size, by default 2 threads a chain.
- `just bench-ethernet` runs the largest capture with each size of the pool.
- rayon is a dependency of the example crates only.
- Lives in: `examples/example_ethernet` (`ram`).
- Tested: `ethernet_ram.rs`.
- Docs: [Keeping what matters of a 10 Gbps link](docs/protocol_analyser.md).
- Open: the kept pieces' copy (`example_capture::window`) and `example_wideband`'s triage stay sequential.

## Repository (`REPO`)

Crates, checks, fuzzing and benches.

### 🚧 REPO-1 crates-by-what-they-touch

- `ww_tape` writes and reads tapes on sinks and sources without std.
- `ww_tape_codecs` holds the codecs, `ww_tape_summary` the summaries, and `ww_tape_fs` everything that names a path.
- The writer, chain and resume build with alloc only, and the codecs build for wasm32 without std (`just check`).
- The codecs work on slices.
- Memory tapes keep their bytes in extents that never move, and `MemPieces::drop_front` frees a tape's oldest pieces.
- A reader checks payload CRCs as `OpenOptions::check_payloads` says: by default a file is checked and a memory tape
  of this process is not.
- Lives in: the workspace crates; features `alloc` and `std` of `ww_tape`.
- Tested: `just check`; fuzz target `tape-stores`.
- Docs: [The crates](docs/tape.md#the-crates).
- Open: definition records without std (`ww_tape`'s owned describe records need `std`), which wait on owned types in
  `shrink_wrap` and `ww_version`.

### ✅ REPO-84 spirit-level-in-lint

- `just lint` and CI run `spl check` with every lint of `spirit_level.toml`.
- The prose lints read the book, the READMEs, AGENTS.md, the CHANGELOG and this file.
- Every crate inherits the workspace lints, the panic-class set included.
- Lives in: `spirit_level.toml`, `justfile` (`lint`).

### ✅ REPO-85 benches-rerun-book-numbers

- Every bench binary takes `--json FILE`, `--color`, `--version` and shell completion through `ww_tape_bench`, and
  records the machine and its load with each table.
- `just bench-book` reruns every number of "Sizes and speeds" into the running machine's directory,
  `docs/bench/x86_64` or `docs/bench/aarch64`.
- `ww_tape_figures` draws each chart and table with every machine, named by its hardware.
- A test keeps the figures and the numbers of the prose current.
- Lives in: `ww_tape_bench`, `ww_tape_bench_report`, `ww_tape_benchmarks`, `ww_tape_figures`.
- Docs: [Sizes and speeds](docs/sizes.md), [Running the benches](docs/benches.md).

### ✅ REPO-86 spirit-level-big-tier

- `spirit_level.toml` extends the big tier, the ai add-on and the units sets.
- The crate map puts every crate in a layer, from the codecs up to the figures; spl checks each edge of cargo's graph
  against it.
- `ww_tape_codecs`, `ww_tape` and `ww_tape_summary` are marked no_std and wasm, and spl builds them so.
- The workspace forbids unsafe code; the crates the map marks unsafe allow it in their own `[lints]`.
- Heap tests, the memory bench and fuzz cases count allocations through one allocator, `ww_tape_testalloc`.
- Clippy's pedantic and cargo groups are on.
- Quantities carry their unit in their type (exact_units, `Duration`): spl's C0033 at deny finds none.
- Lives in: `spirit_level.toml`, `Cargo.toml` (`[workspace.lints]`), `ww_tape_testalloc`.

### ✅ REPO-87 test-coverage

- `just coverage` runs nextest under cargo-llvm-cov: lcov in `target/coverage/lcov.info`, and line coverage per crate
  as a Markdown table (`ww-tape-coverage`).
- CI's coverage job uploads the lcov to Codecov, puts the table in the job summary and keeps the lcov as an artifact.
- Doctests are not measured: cargo-llvm-cov runs them only on a nightly rustdoc.
- Lives in: `justfile` (`coverage`), `ww_tape_coverage`, `.github/workflows/ci.yml` (`coverage`).
- Tested: `ww_tape_coverage` unit tests and `tests/it/main.rs` (the binary on an lcov file).

## Dropped and superseded

Nothing yet.

## Former ids

The first entries came from WireWeaver with `STD` ids, and later ones took `TAPE` ids. Entries moved between areas keep
a row here too.

| Former | Now |
| --- | --- |
| STD-42 | FMT-1 |
| STD-117 | TRACK-1 |
| STD-118 | FMT-3 |
| STD-122 | FMT-4 |
| STD-125 | TRACK-2 |
| STD-127 | FMT-6 |
| STD-129 | FMT-7 |
| STD-134 | FMT-8 |
| STD-135 | TRACK-3 |
| TAPE-3 | FMT-10 |
| TAPE-7 | FMT-11 |
| STD-123 | WRITE-1 |
| STD-132 | WRITE-2, FS-1 |
| TAPE-2 | WRITE-3 |
| TAPE-4 | WRITE-4 |
| TAPE-6 | WRITE-5 |
| TAPE-8 | WRITE-6 |
| TAPE-14 | WRITE-7 |
| STD-124 | READ-1 |
| STD-131 | READ-2 |
| TAPE-9 | READ-3 |
| TAPE-10 | READ-4 |
| STD-119 | CODEC-1 |
| STD-120 | CODEC-2 |
| STD-126 | CODEC-3 |
| STD-130 | CODEC-4 |
| TAPE-5 | CODEC-5 |
| STD-121 | SUM-1 |
| STD-128 | SUM-2 |
| STD-133 | SUM-3 |
| TAPE-13 | BOOK-1 |
| TAPE-12 | REPO-1 |
| FMT-2 | TRACK-1 |
| FMT-5 | TRACK-2 |
| FMT-9 | TRACK-3 |
| FMT-12 | TRACK-4 |
| WRITE-9 | TRACK-5 |
| WRITE-10 | TRACK-6 |
| WRITE-11 | TRACK-7 |
| WRITE-12 | MUX-1 |
| WRITE-13 | MUX-2 |
| WRITE-14 | MUX-3 |
| BOOK-3 | EX-1 |
| BOOK-4 | EX-2 |
| WRITE-15 | EX-3 |
