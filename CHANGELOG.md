# ww_tape changelog

From October 2026, `ww_logbook` and then ww_tape grew inside the wire_weaver repo. In November 2026 it moved to its
own repo ([vhrdtech/ww_tape](https://github.com/vhrdtech/ww_tape)) with its history, fuzz targets and seeds,
benchmarks, golden files and book pages.

## [Unreleased]

### Breaking

- `TrackStart` has a new field `ended`; `InputError` has the new variants `TrackEnded` and `PutWaiting` (TRACK-21).
- ww_tape up to 0.37 refuses to resume a chain after its first `end_tracks`: update every writer first (TRACK-21).
- `ResumeError::GoodBlockAfterCut` has a new field `missing`: match it with `..` or read which proof was missing (WRITE-2).
- After a lost end that may have held items, a track's next chunk is refused until `TapeWriter::accept_next_item` (WRITE-2).
- `FollowError::Replaced` and `RunTooLong` are told once; then a follower gives None, and `ChainFollower::ended` says why (READ-6).
- `FollowError::Removed`: a piece removed while it is read is told once; the next call reads on (READ-6).
- A follower from a `FollowFrom` says `Replaced` at its first call where the file is another recording (READ-6).
- A follower says `Replaced` for a new file with the same numbers and sessions but other data (READ-15).

### Features

- `PieceChain::end_tracks` ends tracks for good: later piece heads leave out their rows once no kept piece needs them (TRACK-21).
- `TapeMux::end_tracks` ends tracks of a chain written from its own thread (TRACK-21).
- `TapeWriter::tracks_undefined` lists tracks with data that the definitions no longer hold, to choose ended ones from (TRACK-21).
- `HeadRead::ended` gives the numbers of tracks whose rows a piece head left out (TRACK-21).
- `ChainFollower::ended` says why a follower gives nothing more, whatever is written (READ-6).
- A follower reads about 1 MiB ahead, not a whole file: catching up takes less memory and time (READ-6).
- `TapeReader::last_data_entries` gives a piece's last listed data blocks without reading its whole index (READ-6).
- `PieceInfo::newest_checkpoint` gives the bytes of the checkpoint a reader started from (READ-6).
- `Resumed::lost_ends` names each older end lost in the middle; `Resumed::items_unproven` lists tracks without a known number (WRITE-2).
- `TapeMux::accept_next_item` states a track's next item number after a lost end; `next_item_proven` tells whether it is needed (MUX-1).
- `TapeWriter::accept_next_item` states a track's next item number; `next_item_proven` tells whether it is needed (WRITE-2).
- `RemoteFile::ask_ranges` fetches exact ranges, many in one request with `Transport::fetch_ranges` and `ranges_max` (READ-14).
- `RemoteFile::is_here` says whether bytes are on this machine, without asking for them or waiting (READ-14).
- `RemoteStats::awaited` gives the bytes that reads and views ask for now and that have not come yet (READ-14).
- `check_ranges` checks a request for ranges at the home: count, bytes, order and end (READ-14).
- `BlockCache` keeps exact ranges beside its blocks; older versions share the directory and ignore them (FS-6).

### Fixes

- A resume goes on past an older end lost in the middle where the blocks behind prove the piece (WRITE-2).
- A piece whose head is lost closes with the rows of every track, not a short close (WRITE-2).
- A piece without its head opens again after a resume wrote on behind a torn end's index (WRITE-2).
- A read error of any kind costs a follower no block: the next call reads the block again (READ-6).
- A follower reads the blocks it held back through the file it has open, not through the path again (READ-6).
- A wait on a follower whose chain ended returns at once (READ-6).
- Bytes that come while a read or an ask looks for them are read at once, not fetched again (READ-14).
- `TrackItems` tells skipped items as lost once, also when the chunk after them doesn't decode (READ-6).
- Definitions and keys of a piece with thousands of head rows read its carried blocks once, not per row (READ-16).
- A chain with thousands of state tracks resumes faster: a block holding many tracks' items is read once (READ-16).
- A resume of pieces with many tracks and many chunks no longer searches every close row for each chunk (READ-16).
- A seal keeps what each head says its piece carries: keyed tracks of a sealed chain read whole (FMT-14).

## [0.37.0] - 2026-12-31

### Breaking

- `PieceInfo::removed`, `PieceSummary::removed`: `Vec<RemovedPiece>` is now `Vec<RemovedHole>`, a row per hole (WRITE-24).
- `ChainReport::removed`: `Vec<RemovedPiece>` is now `Vec<RemovedHole>`; the new field `unproven` lists tapes in holes (WRITE-24).
- `CloseBlock::removed` yields `RemovedHole` in place of `RemovedPiece`; `RemovedHole::from` makes one of a piece (WRITE-24).
- `TapeWriter::removed`: `&[RemovedPiece]` is now `&[RemovedHole]` (WRITE-24).
- `write_close` takes its removed rows as `&[RemovedHole]`, not `&[RemovedPiece]` (WRITE-24).
- `close_len` and `close_padding` take `&[RemovedHole]` in place of the count of rows, and are no longer `const` (WRITE-24).
- `RemovedRefusal` has a new variant `Backwards`, for a hole that is no run of pieces (WRITE-24).
- Releases up to 0.36.0 refuse a piece whose close names a hole of two or more pieces (WRITE-24).

### Features

- Pieces removed next to each other take one row, so a chain's limit counts holes, not pieces (WRITE-24).
- `TapeWriter::record_holes` names runs of removed pieces, a row each (WRITE-24).
- `PieceChain` and `TapeMux::name_removed` name pieces in the next cut's close; `take_deletable` then hands them out (WRITE-24).
- `PieceChain::holes` and `TapeMux::holes` give a chain's holes, at most `REMOVED_HOLES_MAX` (WRITE-24).
- `PieceChain::unproven` names tapes in a hole that are not proven removed; `remove_unproven` deletes them (WRITE-24).

### Fixes

- A resume keeps the removed pieces named by a close whose tail a crash took; they became a gap (WRITE-16).
- `TrackKind::Levels`, `Tree::Levels`, `Layout::Levels` and `TrackItem::Levels` are new variants: a `match` over them needs an arm (TRACK-20).
- ww_tape 0.36.0 and older skip levels tracks; their `verify` answers "does not hold" for such a tape (TRACK-20).
- Do not resume tapes with levels tracks in 0.36.0 or older: the chunks lose their track (TRACK-20).

### Features

- A levels track holds a bank of digital signals of 2, 4 or 9 levels, stored by change (TRACK-20).
- `LevelsWriter` writes levels tracks; `LevelsReader` reads a signal's level at a tick or its changes (TRACK-20).
- `LevelsReader::damage` names each frame and each signal's changes that damage takes (TRACK-20).
- Levels chunks that an older writer listed under no track are found again; the next close names them (TRACK-20).

## [0.36.0] - 2026-12-31

### Breaking

- `writer::near::Near`: `wrote` and `wrote_in_group` take the block's bytes, `writes` those of the call's puts (TRACK-12).

### Features

- `PieceChain::set_cut_policy` and `TapeMux::set_cut_policy` change when a chain being written cuts (WRITE-1, MUX-1).
- `TapeMux::set_summary_block_bytes` sets a track's summary block sizes, `lowest` and `above`; a resumed tree keeps its own (MUX-8).
- `SeriesSummaries`, `SeriesTree` and `EventTree::set_max_block_bytes_by_level` take a `SummaryBlockBytes`, now in `ww_tape_summary` (MUX-8).
- `TapeMux::set_near_policy` changes when definitions and state items are copied in a chain being written (MUX-1).
- `ChainPieces::keys_at_tick` lists a keyed track's keys as of a tick over a chain; `keys_changed` those changed (TRACK-19).
- `TapeReader::lost_stretches` names what no list covers and how many data blocks are missing there; `BlockCount` counts them (FMT-4).

### Fixes

- A closed piece with a damaged final index reads on; `TapeReader::index_loss` tells what no scan found (FMT-4).
- `IndexPage::read_entries` finds a damaged page's entries without a reader; `PieceInfo::index_loss` tells of it (FMT-4).
- A cut after a resume carries the state item in force, never an older one or none (TRACK-5).
- A resume over damage no checkpoint lists leaves plain state items unknown until put again, never an older one (TRACK-5).
- A lookup in a piece closed after a resume over damage names the bytes its index leaves out (TRACK-5).
- A resume goes on behind a whole tail whose close is lost; `Resumed::lost_close` names the bytes (WRITE-2).
- A cut after a resume behind a lost close carries every key when only indexes and closes were damaged (TRACK-8).
- A resume of a piece whose head tells of unread keys before it keeps the keys its rows carry (TRACK-8).
- `Closed::states_unknown` leaves out keyed tracks, which every cut counted there; `keys_unknown` counts theirs (TRACK-8).
- `keys_at` and a resume read a large group of puts in time linear in its blocks and records (WRITE-17, TRACK-8).
- Items sent after a crash inside a piece's end are never summarised twice (MUX-2).
- A file sink's drop ends its lock also while a child started by `posix_spawn` has not run its `exec` (FS-1).
- `TapeWriter::set_near_policy` within a piece holds for the copies of its layout and producer too (TRACK-12).
- A definition's first copy lies 4 KiB past the first record's end; one sector could cost both (TRACK-12).
- A long item put with a use no longer brings the copies of definitions right behind them (TRACK-12).
- A resume keeps the first group of puts after a cut, never an older value called whole (TRACK-8).
- A keyed track first put after a close keeps its keys whole through a crash and a cut (TRACK-8).
- A piece ended right after a crash in its cut holds the definitions, state and keys again (TRACK-5, TRACK-8).
- Removing every older piece right after a cut no longer lets a crash take the keys (TRACK-8).
- `PieceChain::remove` first cuts when 0.35.0 or older closed the last piece without its keys (TRACK-8).
- A chain's resume mends stale keys that 0.17.0 to 0.35.0 carried, from the piece before (TRACK-8).
- `keys_at` no longer calls the keys of a later piece whole when its head is lost (TRACK-8).
- Lookups name the blank end of a file in `uncovered`; they called the older value before it whole (TRACK-5, TRACK-8).
- A close or cut writes the first copies due; a piece of one long chunk held each definition once (TRACK-12).

### Changed

- Checks its saved types with wire_weaver 0.30.0; written bytes stay the same.
- Pieces in memory take little more memory than their bytes, however long a chain drops its oldest (WRITE-5).
- The end of a piece takes less than half the memory per block it lists (FMT-4).
- `ww_tape` with `std` depends on `memmap2`, except on WASM (WRITE-5).

## [0.35.0] - 2026-12-27

### Breaking

- Takes exact_units 0.3.1; a crate that names exact_units beside `ww_tape` needs 0.3 too.

### Features

- `ww_tape_remote` reads files of another machine as a `ByteSource`, over a `Transport` the application brings (READ-14).
- `Reading::Present` answers at once with what is here and fetches the rest in the background (READ-14).
- A `RemoteFolder` opens while the other machine is not reached, with the files read before (READ-14).
- `BlockCache` keeps fetched blocks on disk with their hashes, under one limit per directory (FS-6).
- `ww_tape_fs::positional` reads and writes a file at an offset (FS-6).
- `ChainFollower::over` follows a chain through any `ChainFiles`; `LocalChain`, the file system, stays the default (READ-15).
- `FollowError::Replaced` says that a followed file was replaced by one that does not go on from it (READ-15).
- `MappedTape::over` maps any `MapSource`, which is asked for a range before its pages are read (READ-15).
- `MapError::source_error` gives the error of bytes that did not come, which are never remembered as damage (READ-15).
- `RemoteChain` follows a chain of another machine, a directory of pieces or one file (READ-15).
- `MappedTape` over a `RemoteFile` maps its file in the cache and fetches what an item lacks (READ-15).

### Changed

- Takes shrink_wrap 8c9e7c3 and checks its saved types with wire_weaver 0.27.0; written bytes stay the same.

### Fixes

- A cut carries every key the writer admits; past 4029 blocks of 4 KiB it was refused, `CarryTooLong` (TRACK-8).
- A follower hands out the blocks it held back when a seal rewrites them meanwhile, instead of an error (READ-6).

## [0.34.1] - 2026-12-25

### Fixes

- `ww_tape` without `alloc` builds without a warning again (TRACK-18).

## [0.34.0] - 2026-12-25

### Breaking

- `ClockDef` and `ClockSpec` have the new field `owner`: write zeros for a clock as before (TRACK-7).
- `Numbers::clock` and `Numbers::take_clock` take the clock's owner after its key (TRACK-7).
- Saved types move to wire `w2.1`: a clock definition grows by 32 bytes; `w2.0` tapes still read (TRACK-7).
- `ClockOrigin` has the new variant `Order`: add an arm to a match without a wildcard (TRACK-18).
- Don't resume a tape with clock owners in 0.33 or older: it mixes the owners' clocks (TRACK-7).

### Features

- One clock key defined by two owners is two clocks, each with its own number and maps (TRACK-7).
- `DefinitionsAt::clock_number` finds a clock's number by its key and owner (TRACK-7).
- `ClockSpec::order` defines a clock that counts places, such as a table's rows, and no time (TRACK-18).
- `ClockDef::time_rate` and `time_resolution` give `None` for a clock that counts no time (TRACK-18).
- An order clock with a rate, or in a clock map, is refused by writers and by readers (TRACK-18).
- `WriterOn::Caller` writes a mux's chain on the calling threads, so tapes are written in a browser page (MUX-7).
- `write_queued` writes what such muxes were sent, within a budget of time per frame (MUX-7).

### Changed

- `MuxOptions` has the new field `writer`: `WriterOn::default()` keeps the writing thread (MUX-7).

### Fixes

- A value written after a close reads before the next close: `read_value` called it absent (TRACK-10).

## [0.33.0] - 2026-12-23

### Breaking

- A piece appended to after a close may end in a short close, refused up to 0.32 (FMT-29).
- `piece::Close` has the new field `short`: write `None` for a close with a row for every track (FMT-29).
- `CloseBlock::tracks` of a short close gives its changed rows; `PieceInfo::close` has all of them (FMT-29).
- `WriterOptions` has the new field `close_sync`: write `CloseSync::Synced` for closes as before (WRITE-23).

### Features

- An append to a piece of many tracks adds only the track rows it changed, not one per track (FMT-29).
- `CloseSync::LeftToOs` closes a piece without waiting for the disk; a power failure may take it (WRITE-23).
- `TapeReader::walk_piece` reads a closed piece whose final index is damaged, up to the damage (READ-13).

### Fixes

- A piece written on after its close no longer writes again the definitions it holds near behind (WRITE-22).

### Changed

- `ChainFollower` makes its inotify watch at the first wait: a follower only read with `try_next` holds none (READ-6).

## [0.32.0] - 2026-12-23

### Features

- API bundles, schemas and typed items over 65,535 bytes can be written; 0.30.1 reads them too (TRACK-3).

### Fixes

- A definition no block holds is refused when it is defined, with its size, before it is encoded (TRACK-3).

## [0.31.1] - 2026-12-23

### Features

- A resume that cannot cut a torn end goes on past it where the layout has gaps (`Resumed::padded_to`, WRITE-2).

### Fixes

- A prefix walk reads on past a torn block that names more bytes than the file has left (FMT-7).
- An unclosed piece with a damaged older index block tells the gaps, copies and torn groups before it (FMT-4).

### Changed

- Checks its saved types with wire_weaver 0.19.0; nothing changes for users of the crate.

## [0.31.0] - 2026-12-23

### Changed

- **Breaking:** takes exact_units 0.2.0, with ww_base and wire_weaver 0.18 on it.

## [0.30.1] - 2026-12-22

### Changed

- A usage error for a missing argument or subcommand lists the choices with their help texts.
- Closing or cutting a piece with thousands of state tracks is several times faster.

### Fixes

- An unclosed piece with more than 8737 blocks between checkpoints reads whole, also in files already written (FMT-4).

## [0.30.0] - 2026-12-13

### Breaking

- `Starts::period` is `Starts::period_ticks`: rename the call; the value is the same (REPO-86).
- `Clock::now_ms` and `ClockRef::now_ms` are `now`, a `Duration` since the origin: return `Duration::from_millis(ms)` (REPO-86).
- `ww_tape_bench_report`: `Table::seconds` is `Table::took`, a `Duration`; the JSON keeps `seconds` (REPO-86).
- `example_capture::rf`: `Rf::seconds` is `Rf::length`, a `Duration`; `BURSTS_MS` and `BURST_MS` are `BURST_STARTS` and `BURST_LENGTH` (REPO-86).
- `example_wideband`: `Wideband::ms` is `Wideband::length`, a `Duration` (REPO-86).
- `example_ethernet`: `Link::micros` is `Link::length`, a `Duration`; `Ipv4::ttl` is `Ipv4::hop_limit` (REPO-86).
- `example_drive`: `Drive::minutes`, `block_ms`, `piece_minutes` are typed `length`, `block`, `piece`; `BOOT_UNIX_NS` is `BOOT_AT`, `fault_us` is `fault_at`; signals typed (REPO-86).

## [0.29.0] - 2026-12-13

### Breaking

- `PieceChain::remove` and `TapeMux::remove` return `Option<PiecesLeft>`: handle the pieces whose delete failed (WRITE-20).

### Fixes

- A failed piece delete no longer stops the chain; the next removal deletes the files left (WRITE-20).

## [0.28.3] - 2026-12-12

### Features

- `TapeMux::remove` removes closed pieces, `TapeMux::with_store` reaches the store, such as to label pieces (MUX-6).

### Fixes

- A follower whose next piece file was trimmed before it got there goes on at the first piece there (MUX-6).

## [0.28.2] - 2026-12-12

### Features

- `set_track` gives a chunk or summary block another track number, its CRCs rewritten (WRITE-18).
- Piece files take a label after the seq, `00000042-2026-12-12.wwt`, set with `FilePieces::set_next_label` (FS-4).

## [0.28.1] - 2026-12-08

### Features

- `just coverage`: line coverage of the nextest suite, lcov and a table per crate in `target/coverage/` (REPO-87).

## [0.28.0] - 2026-12-08

### Breaking

- Tapes of format version 1, written up to 0.27, are refused (`ReadError::Version`); record them again (FMT-28).

## [0.27.1] - 2026-12-08

### Features

- `series_timeline` of a piece stating stretches reads only the stretch rows again, no entries or heads (FMT-27).

### Fixes

- `SeriesTimeline` joins chunks of one grid and scale whose samples overlap, as stretch rows do, not refusing one (FMT-10).

## [0.27.0] - 2026-12-08

### Breaking

- `PieceInfo` drops `head`, `head_error`, `summary` and `integrity`: call `TapeReader::head` or `summary`; `chain` returns a `Result` (READ-12).

### Features

- A closed piece opens by its tail in 3 reads, not 7; its head reads on first need (READ-12).
- A reader keeps a closed piece's final index heads: later page, stretch and entry lookups read none (READ-12).

## [0.26.2] - 2026-12-08

### Fixes

- `series_timeline` reads entries and heads again: stretch rows disagreed with heads at extreme scales (FMT-27).

## [0.26.1] - 2026-12-07

### Features

- `series_timeline` of a piece stating stretches reads only the stretch rows, no entries or heads (FMT-27).

## [0.26.0] - 2026-12-07

### Breaking

- State page rows count puts not a copy; rows grow to 112 bytes; older final indexes are refused (FMT-26).

### Features

- The reading chapter teaches pages, level lists, group facts, stretches and state by tick, from the drive's numbers (BOOK-9).

## [0.25.1] - 2026-12-07

### Features

- Every fixed head and row is read and written in place as a zerocopy struct; bytes are unchanged (FMT-25).

## [0.25.0] - 2026-12-07

### Breaking

- `ListKey` gains `state_track`: definitions and each state track's puts get their own lists; 0.24.0 finals are scanned (FMT-24).

### Features

- `TapeReader::state_at_tick` and `state_entries_in` read only the index pages a state track's ticks can be in (FMT-24).

## [0.24.0] - 2026-12-07

### Breaking

- `PageRow` gains `kept` (`KeptFacts`, a page's group facts) and `number`; 0.23.0 final indexes are scanned (FMT-23).

### Fixes

- A reclosed piece whose checkpoint chain breaks after a torn append keeps its last whole close in force (WRITE-7).

## [0.23.1] - 2026-12-07

### Fixes

- Series nodes at one scale merge in place: a 1 MiB chunk of summaries allocates 694 times, not 1206 (SUM-1).
- Series nodes merge into their parent without a copy: a 1 MiB summary chunk allocates 438 times, not 694 (SUM-1).
- Time and lengths columns pack their groups without a vector each: 2 allocations a 4096-item column, not 40 (CODEC-2).

## [0.23.0] - 2026-12-07

### Breaking

- A final index lists each track's entries by kind, summary tree and level; older readers refuse it (FMT-22).
- `IndexBlock::{tracks, track, track_range, track_entries}`, `track_count`, `TRACK_LEN` become `lists`, `track_lists`, `list_range`, `list_entries`, `list_count`, `LIST_LEN` (FMT-22).

## [0.22.1] - 2026-12-07

### Features

- `IndexPage::read_entries` reads a page from the bytes alone, without a reader; `page_entries` builds on it (FMT-18).
- `TapeReader::piece_pages` lists every track's pages of a piece, reading each final block's head and rows once (FMT-18).
- `IndexPage::span` names where a final page's entries lie, so a reader can report a damaged page (FMT-18).
- `index::in_file_order` is public, for readers that merge the entries of several pages (FMT-18).

### Fixes

- Recovery skips an index block inside an item, such as a carried tape's, and keeps the piece whole (READ-10).

## [0.22.0] - 2026-12-06

### Breaking

- A final index pages each track's entries; readers older than this one refuse it (FMT-18).
- Final indexes written before paged indexes are skipped; their pieces read from checkpoints or a scan (FMT-18, FMT-21).
- A final index's track rows are 48 bytes, followed by stretch rows; older readers refuse it (FMT-19).
- Index heads state entry and row lengths; entries are 120 bytes, and older readers refuse the blocks (FMT-20).
- Series summaries keep minimum and maximum at the element's width; older blocks of narrower elements are refused (SUM-4).
- Index heads hold a kind byte and flags; a close names its final index's kind; unknown kinds are skipped (FMT-21).

### Features

- `TapeReader::track_pages` and `page_entries`: a track's index entries a page at a time, each page checked alone (FMT-18).
- `GridFollow` and `EntrySpan`: the rule `series_timeline` follows a grid through index entries by, for other readers (FMT-16).
- `TapeReader::series_stretches`, `StretchRow`: a series track's runs on one grid, from the final index (FMT-19).
- `series_timeline` of a closed piece reads no chunk head; verify checks each chunk against its stretch (FMT-19).
- `RowLens` and `write_index_as`: an index block with longer rows, as a later writer writes it (FMT-20).

### Fixes

- A seal copies a checked block of a kind it doesn't know as it is, no longer refusing it (FMT-21).
- A summary block of an unknown tree reads as a block, no longer as damage; `SummaryError::UnknownTree` names it (FMT-21).
- A series chunk appended after a close is marked a grid start only where due, so the piece verifies (FMT-16).

## [0.21.0] - 2026-12-05

### Breaking

- `SeriesNode` gains `bits`, the `BitStats` per channel of a series of bits (SUM-5).
- `SeriesStats::all` of `Bool` is empty: a series of bits declares a base shift alone (SUM-5).
- Saved types move to wire `w2.0`: 0.20.0 calls bit summary tapes damaged, its tapes still read (SUM-5).
- `Producer` gains `wire`; build it with `Producer::new` (TRACK-15).

### Features

- Bit summaries: per node a `Bool` series keeps first and last value, true samples, transitions and edges (SUM-5).
- `bool` is a summary `Scalar`: `SeriesSummaries`, `GridHandle` and sender leaves build bit summaries (SUM-5).
- Each tape states its wire line (`Producer::wire`); readers refuse a newer major line: `ReadError::WireLine` (TRACK-15).

## [0.20.0] - 2026-12-05

### Breaking

- `TypeRef` and `Items::WireWeaver` gain `wire`, their crate's wire version; set it from the crate's declaration (TRACK-14).
- Writers refuse tracks and typed items of types on wire `w0` or stating none: `DescribeError::WireLine` (TRACK-14).

### Features

- `StoredType::check_read`: a reader refuses a track's type stored on another wire line (TRACK-14).

## [0.19.1] - 2026-12-03

### Features

- `Describe` and the types it names declare wire line `w1.0`, so files saving them compare by line (TRACK-13).

## [0.19.0] - 2026-12-03

### Features

- `Chunk::read_prefix` and `prefix_len`: a chunk's head and chosen columns from the block's first bytes, each segment held checked (READ-9).
- `BlockError::BadSegment`: a payload segment of a prefix doesn't match its CRC (READ-9).

## [0.18.0] - 2026-12-03

### Features

- `ww_tape_fs::mapped` on Windows: a view of the sealed bytes, files known by volume serial and file id (READ-7).
- `FsError::Mapped`: Windows refuses a resume's cut of a file a reader maps (READ-7).

### Fixes

- A resume on Windows cuts a torn end; it failed with access denied (WRITE-2).
- `ww_tape_fs` and its heap tests build for Windows without warnings (READ-6, TRACK-10).

## [0.17.4] - 2026-12-02

### Features

- `PieceInfo::without_entries`: a piece as found, without the index entries a scan gave (READ-8).

## [0.17.3] - 2026-12-02

### Features

- `FollowFrom::after_close`: a follower of a one-file chain starts right after a closed piece, at the next piece's head (READ-6).

## [0.17.2] - 2026-12-02

### Features

- `ChainFollower::wake`: a `FollowWake` that waits for the chain's files without holding the follower (READ-6).
- `ChainFollower::from_checkpoint`: a follower that starts right after a piece's newest checkpoint a reader found (READ-6).
- `Definitions::take_items` holds definitions given as items, as `TapeReader::definitions_at` gives them (READ-6).

### Fixes

- A follower of a one-file chain named by a bare file name wakes on inotify, not only by poll (READ-6).
- `TapeMux`'s writing thread no longer allocates building the owners due on a unit with no cut (MUX-4).

## [0.17.1] - 2026-12-01

### Features

- `ww_tape_fs::mapped`: a file mapped into memory, its items handed out as slices of the mapping (READ-7).
- `Chunk::segment_crc`: the CRC a chunk's head states for a payload segment (READ-7).

## [0.17.0] - 2026-11-30

### Breaking

- Bench reports carry no host name: `Machine::host` is gone; a report names the hardware only (REPO-85).

### Features

- Book: every bench chart and table shows the x86-64 and the AArch64 machine, named by hardware (REPO-85).
- Book: a sentence quoting a measured time names its machine; a test holds prose numbers to that (REPO-85).
- Book: "Running the benches", a page of its own beside "Sizes and speeds" (REPO-85).
- Book: the hash numbers say that AArch64 runs BLAKE3's portable code, without NEON (REPO-85).
- `just bench-book` writes into the running machine's directory, `docs/bench/x86_64` or `docs/bench/aarch64` (REPO-85).

### Fixes

- A bench report names an AArch64 CPU from its cores' MIDR implementer and part, not `unknown CPU` (REPO-85).
- A keyed carry a crash tore or never wrote reads as not whole, not as missing keys (TRACK-8).
- A resume after a torn carry carries the keys again; `DefinitionsAt::not_carried` names its tracks (TRACK-8).

## [0.16.2] - 2026-11-30

### Fixes

- A cut past one run's carried blocks leaves out the oldest tracks; keyed and wanted alone get `CarryTooLong` (WRITE-17).
- Defining a track or clock no longer walks every number taken: 100k tracks take 0.19 s (TRACK-7).

## [0.16.1] - 2026-11-26

### Features

- Book: built with the book kit vhrd-zensical 0.3.1 (BOOK-8).
- Book: parts by reading level, Introduction, Basic, Advanced and Nomicon, then Reference and Articles shelves (BOOK-8).
- Book: `vz check` holds the nav to `book_checks.toml` in `just test` and `just book-check` (BOOK-8).
- Book: every `rust` block is a section of a test that runs; the page doctests are gone (BOOK-8).
- Book: the program outputs a page shows live in `docs/generated/`, written by tests; a stale one fails (BOOK-8).
- Book: smaller pages with a figure for each mechanism, to spl's reading lints (BOOK-8).
- Book: the format reference's byte layouts are tables, held to the module docs' layouts by a test (BOOK-8).
- Book: commands are `console` blocks, and each program output shows the command that prints it (BOOK-8).
- Example `example_settings`: parameters on a keyed state track, a group of puts, a firmware image on a bytes track (BOOK-8).

### Fixes

- Seal refuses a chunk of an unknown version or kind instead of filling its CRCs as version 1 (FMT-14).

## [0.16.0] - 2026-11-26

### Breaking

- Format: every definition and plain state item gets a first copy 4 KiB on without a use; goldens rewritten (TRACK-12).
- `StatePolicy::DEFAULT.copies` is 2; resuming a piece written with 1 copy needs that policy in its layout (TRACK-12).
- `NearPolicy` gains `copy_first`: struct literals add it or take `..NearPolicy::default()` (TRACK-12).
- A call's bundles and schemas go into blocks of puts of their own, before its other records (TRACK-12).

### Features

- Losing a piece's first 4 KiB loses no definition, layout or producer, so raw-media walks read past gaps (TRACK-12).

### Fixes

- A cut by bytes counts the close's rows and a call's first copies: pieces stay within carry and budget (TRACK-12).

## [0.15.0] - 2026-11-25

### Breaking

- Format: keyed puts are block kind 16, `BlockKind::KeyedPuts`; header bit 6 and `FLAG_KEYED` are retired (FMT-17).
- Format: coded records blocks are kind 15, `BlockKind::CodedRecords`; header bit 0 and `FLAG_BODY_CODED` are retired (FMT-17).
- Format: a tile's summary blocks are kind 17, `BlockKind::TileSummary`; header bit 5 and `FLAG_TILE` are retired (FMT-17).
- Format: header bits 1 and 3 join the block contract; an unknown kind with bit 3 reads `Checked::Unchecked` (FMT-17).
- Files of 0.14 holding coded records, keyed puts or tile summaries no longer read: write them again (FMT-17).
- `BlockError` gains `Unverified`, `Checked` gains `Unchecked`: a salvage walk never goes on at such a block (FMT-17).

## [0.14.0] - 2026-11-25

### Breaking

- Series chunks carry `FLAG_GRID_START` and entry bit 3 where a grid starts or order breaks; upgrade readers (FMT-16).
- A caller's series chunk must carry its grid start mark exactly when due, else `InputError::Flags`; use `mark_grid_start` (FMT-16).
- `IndexEntry` gains `grid_start`: struct literals add it; `ReadError` gains `GridStart` (FMT-16).

### Features

- `TapeReader::series_timeline` reads the index, and heads only where a grid or piece starts or samples are lost (FMT-16).
- `relay_block` restamps a relayed chunk's grid start mark; `verify` refuses a wrong mark (FMT-16).

## [0.13.0] - 2026-11-25

### Breaking

- `TrackKind::Bytes` is a new track kind; older readers read it as unknown and its parts as events (TRACK-10).
- `TrackFacts` gains `bytes`; `DescribeError` gains `BytesTrack` and `BytesPart` (TRACK-10).
- `MuxError` gains `Bytes` (TRACK-10).
- `CutPolicy::bytes` leaves out a piece's carry, so chains cut elsewhere; `PieceChain::puts_cut_due` is gone, call `cut_due` (WRITE-1).

### Features

- Bytes tracks: a value written streamed as parts, read whole with its BLAKE3 hash checked (TRACK-10).
- `read_value` reads a value across pieces; a torn value or one over a removed piece reads as absent (TRACK-10).
- `TapeMux::bytes` gives a `BytesHandle`, one per track, numbering parts from the chain; parts go through the queue (TRACK-10).
- `TapeWriter::next_item` and `PieceChain::next_item` name a track's next item; a bytes part below it is refused (TRACK-10).
- `read_value` reads the parts deciding an absence whole, names a removed seal piece a gap, keeps no part list (TRACK-10).
- Fuzz targets `tape-bytes` and `tape-bytes-hostile` check values read from any bytes and from forged parts (TRACK-10).
- `TapeWriter::carried_bytes`, `TapeWriter::data_bytes` and `PieceChain::as_carry` tell and extend what a piece's carry takes (WRITE-1).

### Fixes

- A carry at or past the cut budget no longer makes a chain or mux cut before every put (WRITE-1).
- A chunk written in steady state allocates twice, down from 22 in 0.12.0 (WRITE-4).
- A put in steady state allocates 15 times, down from 44 in 0.12.0 (WRITE-4).

## [0.12.0] - 2026-11-25

### Breaking

- `PieceChain` cuts before puts too, and `CutPolicy::bytes` counts the final index: the same input cuts elsewhere (WRITE-1).

### Features

- `TapeMux::put_definitions` puts tracks without data into the chain, again after each cut (MUX-5).
- `TapeWriter::put_definitions` and `PieceChain::put_definitions` put the definitions of tracks without data (MUX-5).
- `TapeWriter::closed_bytes` and `PieceChain::puts_cut_due` tell a piece's size once closed and a cut due before puts (WRITE-1).

### Fixes

- A put while a unit is open goes into the unit's run instead of splitting it (FMT-15).
- A group put or relayed while a unit is open waits whole and follows the unit's last chunk (FMT-15).
- A put behind such a waiting group waits too, keeping its order after the unit (FMT-15).
- A close inside an open unit writes the puts waiting for it after the unit's blocks; nothing is cut (FMT-15).
- Keyed puts waiting behind a group count toward the carry's limits (FMT-15).
- A put past the bytes held behind a group is refused with `InputError::WaitingTooLong` (FMT-15).

## [0.11.0] - 2026-11-25

### Breaking

- Header bit 6 (`FLAG_KEYED`) marks keyed state blocks; older readers misread them: upgrade readers (TRACK-8).
- Index entry flags bit 5 and 6 mark keyed records and deletions; older readers refuse such entries (TRACK-8).
- `IndexEntry` gains `key` and `deleted`, `StateEntry` gains `deleted`: struct literals add them (TRACK-8).
- `Slot` gains `Keyed`; `Slot::of` takes whether the record's block is keyed (TRACK-8).
- `TrackFacts` gains `keyed`; `mux::Unit::Put` gains `keyed`; `DescribeError` and `CallError` gain variants (TRACK-8).
- Head row flag bit 2 (`ROW_KEYS_CARRIED`) marks a carried keyed track; older readers refuse such heads (TRACK-8).
- `TrackStart` gains `keys_carried`, `Closed` gains `keys_unknown`, `KeysAt` and `Lookup` gain `not_carried` (TRACK-8).
- Head and close flag bit 1 (`unlisted_keys_unknown`): after damage, a keyed track without a row may have older keys (TRACK-8).
- `GroupPut::item` is a `GroupItem`, `State` or `Key`: build puts with `GroupPut::state` (TRACK-8).
- `mux::Unit::Group` holds `GroupUnitPut`s, each with `keyed` (TRACK-8).
- `InputError::CarryFull`, `ResumeError::KeysUnknown`, `ResumeError::KeysUndefined` and `DescribeError::KeyCollision` are new variants (TRACK-8).

### Features

- `TrackRepeat::Keyed`: a state track of many keys, the newest record per key in force (TRACK-8).
- `put_key` and `delete_key` on `TapeWriter`, `PieceChain` and the mux's `StateHandle` put by key (TRACK-8).
- The index lists a keyed record by key head, length and hash: `key_entries` and `key_slots` read the index only (TRACK-8).
- `key_at`, `key_history` and `keys_at` read a key's record at a place, its history and a prefix's live keys (TRACK-8).
- Fuzz targets `tape-keyed` and `tape-keyed-hostile` check keyed items, entries, lookups and resume (TRACK-8).
- A cut carries every live key of a keyed track; a piece read alone holds them or says not (TRACK-8).
- A put by key past the carry's limit, or of another live key's id, is refused (TRACK-8).
- Groups of puts take keys and deletions: `put_group`, a relayed group and the mux's `GroupHandle` (TRACK-8).

### Fixes

- A resume takes nothing of a group of puts with a damaged block, as readers drop it (WRITE-17).
- A piece of puts alone, without a head, resumes in its own session: readers take the blocks after (WRITE-2).
- A resume decides a group's blocks by the reader's rule: forged group marks never make the carry differ (TRACK-8).
- A follower drops a group whose marks break it, by the same rule, `ww_tape::group_marks::link` (TRACK-8).

## [0.10.1] - 2026-11-24

### Features

- spirit_level checks the big tier with a crate map of layers; Clippy's pedantic set is on (REPO-86).
- `IntoIterator` for `&Starts` and `&Payloads`: a `for` loop takes them borrowed (REPO-86).
- The book kit pins `vhrd-zensical[zensical]==0.2.1` from PyPI, not the git tag (BOOK-7).

## [0.10.0] - 2026-11-24

### Breaking

- A scan drops a run torn before its last block: no record of a torn group or unit (WRITE-17).
- `FollowError::RunTooLong`: a follower stops at a run of more than `RUN_BLOCKS_MAX` blocks (WRITE-17).
- Format: header bit 8 `FLAG_GROUP` marks a group's blocks; readers drop a damaged group whole (WRITE-17).
- Format: header bit 9 `FLAG_GROUP_START` marks a group's first block; a group after damage stays whole (WRITE-17).
- `TrackDef` gains `defined_twice`, written after `relations`; every track definition's bytes change, old files read false (TRACK-9).
- `TrackSpec` and `TrackFacts` gain `defined_twice`: a struct literal adds `defined_twice: false` (TRACK-9).

### Features

- `TapeWriter::put_group` and `PieceChain::put_group` put items on several state tracks, taken whole or not at all (WRITE-17).
- `TapeMux::group` gives a `GroupHandle` that sends a group of puts through the mux (WRITE-17).
- `PieceInfo::dropped_runs` and `Resumed::dropped_run` name the runs a reader or a resume dropped (WRITE-17).
- A follower keeps a run's block places, not bytes, and takes definitions as it hands blocks out (WRITE-17).
- `GroupHandle::put_group` refuses a track twice or items past `GROUP_BYTES_MAX` at the call (`CallError::Group`) (WRITE-17).
- A relay holds a producer's group of puts until its last block and writes it whole (WRITE-17).
- A relay holds a group per producer, so interleaved producers keep their groups; a dropped group is an error (WRITE-17).
- A relayed group puts one item per state track; held records count their overhead against `RELAY_HELD_BYTES_MAX` (WRITE-17).
- A track with `defined_twice` has each definition it needs written in two blocks at once (TRACK-9).
- Header bit 7 `FLAG_TWICE` marks such blocks; each copy follows its run, and a resume writes missing copies (TRACK-9).

## [0.9.1] - 2026-11-24

### Features

- The book explains grids in "Fields and images over time", with `example_thermal` and `example_images` as tested cases (BOOK-5).
- `ChainFollower::track_of` and `TrackItems::owned` follow one owner's track; `ChainFollower::owner` names the piece's owner (READ-6).
- `ChunkSender::send_placed` gives a `Placing` receipt: the chunk's piece, offset, length and unit hash once placed (MUX-4).
- `TapeMux::summarized_chunks` gives a `ChunkSender` whose chunks carry `Leaves`: the mux's summary tree, as a typed handle's (MUX-4).
- `ChunkSender::event_runs` and `sample_leaves` compute a chunk's leaves on the caller's thread; `EventRuns::fields` names its fields (MUX-4).
- `TapeMux::put_item` puts a typed item and carries it into later pieces as `ItemCarry` says; `release_item` ends it (MUX-4).
- `TapeWriter::carried_owners` names the owners of the tracks a piece head carries; `track_owner` names one track's (MUX-4).
- `Definitions::track_identity` gives a held track's id and owner (READ-6).
- The book moves to the `vhrd_zensical` kit: renamed extension ids and assets, abbreviations in `docs/abbreviations.toml` (BOOK-6).

### Fixes

- An `ItemCarry::Owner` item follows its owner's first data into a piece whose head carries none of its tracks (MUX-4).
- Carrying held items never cuts: an item a full piece refuses waits for the next (MUX-4).
- A `put_item` that cuts carries the held items into the piece it starts (MUX-4).
- `TapeMux::put_item` refuses an item past `HELD_ITEMS_MAX` or `HELD_ITEM_BYTES_MAX` held, as `CallError::HeldItems` (MUX-4).
- A second `Placing::try_take` gives None, not a lost placement (MUX-4).

## [0.9.0] - 2026-11-24

### Breaking

- A grid chunk's byte 83 holds its overview level; 0.8 readers read overview chunks as damaged: upgrade readers (FMT-15).
- `FLAG_WITH_NEXT` also marks a unit's chunks but the last, such as a tile chunk's; callers may pass it (FMT-15).
- `ChunkHead` gains `level`: a struct literal adds `level: 0` (FMT-15).
- Column kinds 9, 10 and 11 hold overview min, max and mean, only in overview chunks (FMT-15).
- `TileLayout` carries the downsampled axes: `grid_tiles` refuses a box whose layout lacks the definition's (FMT-15).
- `SeriesError` gains `LevelOutside`: a writer refuses an overview level past the grid's levels (FMT-15).
- A grid with downsampled axes and even tile extents gets overview chunks; `CallError::StepTooLarge` counts them (FMT-15).

### Features

- `TileLayout::overview`, `overview_levels` and `level_for` give a grid's space overview levels and pick one (FMT-15).
- `Overview` reads an overview chunk's min, max and mean columns in place (FMT-15).
- `grid_tiles` finds the overview chunks of the level its box's layout is of (FMT-15).
- `OverviewCells` halves a tile's cells level by level: min, max and means rounded ties to even (FMT-15).
- `GridHandle` writes each tile chunk and its overview chunks as one unit; a resume drops a torn unit whole (FMT-15).
- `TapeWriter::write_chunk_unit` and `PieceChain::write_unit` write chunks as one unit, cut before it, never inside (FMT-15).
- A writer refuses a unit past `UNIT_CHUNKS_MAX` (17) chunks, relayed ones too: `InputError::UnitTooLong` (FMT-15).
- `write_chunk_unit` checks every chunk first; a failure after its first chunk is written stops the writer (FMT-15).

## [0.8.1] - 2026-11-24

### Features

- `Resumed::numbers_unread` counts the track and clock definitions a chain resume could not read (TRACK-7).

### Fixes

- A chain resume reads its numbers from every closed piece present, also when it starts a new piece (TRACK-7).
- A chain resumed after its close keeps the numbers of tracks and clocks its last piece defined (TRACK-7).
- A chain resume reads only the track and clock definitions of its pieces, never their bundles or schemas (TRACK-7).

## [0.8.0] - 2026-11-24

### Breaking

- `SeriesHandle` and `SeriesOptions` are `GridHandle` and `GridOptions`; `TapeMux::series` is `TapeMux::grid` (FMT-15).
- `GridOptions::chunk_samples` is `chunk_steps`, `CHUNK_SAMPLES_DEFAULT` is `CHUNK_STEPS_DEFAULT` (FMT-15).
- `ItemError::PartialFrame { stride }` is `PartialStep { scalars }`: a push takes whole time steps (FMT-15).
- `SummaryHead` gains `tile`, a grid tile's coordinates: a struct literal adds `tile: TileCoords::NONE` (FMT-15).
- `SeriesStart` gains `tile` and `tile_cells`: a series' literal adds `tile: TileCoords::NONE, tile_cells: 1` (FMT-15).
- A tile's summary block sets `FLAG_TILE`, its tile after the scale; 0.7 readers refuse it: upgrade readers (FMT-15).
- A tile's summary index entry carries its tile number; 0.7 readers refuse that index block (FMT-15).
- `PieceStore` gains `first_from`, `remove` and `drop_front`: a store of its own implements them (WRITE-16).
- `ResumeError` gains `Gap` and `HeadLost { seq: Option<u64> }`, `RemovedRefusal` gains `NotAtHand` and `InTape`, `FsError` gains `Whole` (WRITE-16).

### Features

- `GridHandle` splits a grid's time steps into the open chunk of each tile; `TapeMux::grid_box` writes one box (FMT-15).
- A tile's time step over a chunk's bytes or a block is refused with `CallError::StepTooLarge` (FMT-15).
- `TileLayout::cell_range` and `tile_cells` give a tile's cells, fewer at an axis' far edge (FMT-15).
- A grid tile's summary tree: an item is a time step, a node the tile's cells over its steps (FMT-15).
- `SeriesLeaves::of_tile` computes a tile's leaves, a time step of the tile's cells per item (FMT-15).
- `TapeReader::grid_summaries` finds the summary blocks of a level of the tiles in a box (FMT-15).
- `region_timeline` merges the tiles' nodes in a box into a region's timeline, at tile resolution (FMT-15).
- The writer refuses a summary block naming a tile its grid doesn't hold, or none on a grid (FMT-15).
- `GridHandle` builds each tile's summaries; a resumed mux rebuilds the tile trees of the torn piece (FMT-15).
- `ww_tape_fs::check` verifies and range-hashes many pieces at once; cargo feature `parallel` spreads them over rayon (FS-2).
- A chain resumes from its lowest piece, over holes its closes name as removed; others refuse with `ResumeError::Gap` (WRITE-16).
- `PieceChain::remove` names, syncs, then deletes removed pieces; a crash between leaves a chain that resumes (WRITE-16).
- `TapeWriter::close_and_go_on` closes the piece, synced, and writes on after the close as a resume would (WRITE-16).

## [0.7.0] - 2026-11-23

### Breaking

- Index entries are 128 bytes, 120..128 reserved; goldens rewritten. Pieces of 120-byte entries still read (FMT-15).
- `SeriesDef` is `GridDef`: a series is the grid of no fixed axes (FMT-15).
- `GridDef` gains fixed `axes`: struct literals add `axes: RefVec::new()`; a series definition grows 0 or 1 byte (FMT-15).
- `ChunkHead` gains `tile`, a grid chunk's tile coordinates: a struct literal adds `tile: TileCoords::NONE` (FMT-15).
- `IndexEntry::decode` takes the first `ENTRY_READ_LEN` (120) bytes of an entry, not `ENTRY_LEN` (FMT-15).
- `IndexEntry` gains `tile` and `TrackFacts` gains `tiles`: struct literals add `tile: None`, `tiles: TileLayout::SERIES` (FMT-15).

### Features

- `GridDef` takes up to 31 fixed axes, regular or listed, with a downsample flag; `TileLayout` packs tile numbers (FMT-15).
- A grid chunk's head carries its tile coordinates after the scale, their count at byte 82 (FMT-15).
- A grid chunk's index entry carries its tile number at bytes 72..88 (FMT-15).
- The writer refuses a grid chunk whose coordinates name no tile of its grid (FMT-15).
- `TapeReader::grid_tiles` finds a time range's chunks in a box of cells from the index, refusing another grid's box (FMT-15).

## [0.6.0] - 2026-11-23

### Breaking

- `EventsHandle::seal` and `SeriesHandle::seal` are `complete`, `seal_async` is `complete_async`: seal names the integrity raise only (MUX-2).
- `MuxStats::latency_seal_count` is `latency_complete_count` (MUX-2).
- `SeriesLeaves::seal` and `EventRuns::seal` are `complete` (SUM-1).
- A store takes the piece names: `Tapes` is `PieceStore`, `MemTapes` is `MemPieces`, `MemTape` is `MemPiece` (WRITE-1, WRITE-5).
- `ww_tape_fs::Files` is `FilePieces` (FS-1).
- `PieceChain::tapes` is `store` (WRITE-1).

## [0.5.0] - 2026-11-23

### Breaking

- `WriterOptions` gains `integrity`: a struct literal adds it or `..WriterOptions::default()` (FMT-14).
- `IndexEntry::unhashed`, `PieceSummary::integrity`, `Verification::integrity` and `RangeHash::unprotected` are new fields (FMT-14).
- `IndexError::UnhandledIntegrity`, `IndexError::Unhashed` and `BlockError::PayloadUnchecked` are gone: every level reads (FMT-14).
- A memory tape of this process reads without payload CRCs by default; `PayloadCheck::Always` checks them (REPO-1).
- `OpenOptions` gains `check_payloads`: a struct literal adds it or `..OpenOptions::default()` (REPO-1).
- `EncodedPayloads::from_parts` takes a `PayloadCodec` first; pass `PayloadCodec::Auto` for the bytes as before (CODEC-3).
- `ww_tape_example` is `example_drive`; the cases are `example_rf`, `example_ethernet`, `example_wideband`, shared parts `example_capture` (EX-5).
- `RamCapture` gains `triage_threads`: a struct literal adds it or `..RamCapture::full()` (EX-8).
- `window::run`, `RamCapture::run` and `RfCapture::run` take their kept stores and source by value (EX-5).
- The RF recording is `example_rf::{record, record_on, write_file}`; `cargo run -p example_rf` runs the two chains (EX-5).
- `MuxStats::latency_seals` is `latency_seal_count`, a unit in its name (MUX-1).

### Features

- `example_ethernet` decodes a piece's chunks on a rayon pool, 2 threads a chain; `bench-ethernet` sweeps its size (EX-8).
- Pieces of `Integrity::CrcOnly` skip hashes, of `None` payload CRCs too; readers read every level (FMT-14).
- `Checked::Unprotected`, `ChainLink::Unproven` and `RangeHash::unprotected` say what a lower level left unchecked (FMT-14).
- Mux handles hash no payload when the chain's pieces are below `Integrity::Full` (FMT-14).
- `TapeWriter::seal_on` and `MemTapes::seal` raise a closed piece to `Integrity::Full`, the bytes a Full writer writes (FMT-14).
- Book page "Fewer checks, sealed later": the integrity levels, the seal and their measured cost (FMT-14).
- `just bench-levels` times chunk writes at each integrity level and the seal of the lower ones (FMT-14).
- Fuzz target `tape-seal`: mutated pieces and chains below Full give Full's bytes or a refusal (FMT-14).
- `ww_tape_fs::writer::seal` seals a closed file in place, crash-safe: each piece head is written last (FMT-14).
- `example_ethernet` writes its `frames` raw by default; `Link::payload(PayloadMix::Plain)` makes compressible payloads (EX-6).
- `just bench-ethernet` measures bytes kept and CPU per frame for random and plaintext payloads, Raw and Auto (EX-6).
- `just bench-wideband` reports bytes and CPU time per sample under each sample codec (EX-6).
- The payload codec is a writer's choice per track: `PayloadCodec` Auto, Raw or named; `EventsOptions::payload_codec` (CODEC-3).
- Payload codecs past raw sit in the `payloads::CODERS` registry; format.md says how a codec is added (CODEC-3).
- `Block::read_unverified` skips payload CRCs, not structure checks; `Block::checked` says how a block was read (REPO-1).
- `just bench-read-check` times `read_block` of chunks and records blocks, payload CRCs checked and not (REPO-1).
- `window::start` and each case's `start` hand out the running memory window, so a viewer follows it live (EX-5).
- `example_ethernet`, `example_wideband` and `example_rf` binaries run each case headless, `main` read as a block diagram (EX-5).
- `Drive::record_unplaced` records the drive's hour through the mux without a writer round trip per act (EX-3).
- Book pages on a 10 Gbps link and a fast band captured into memory, measured by benches (EX-2, EX-4).
- `example_ethernet`: a protocol analyser's frames and decoded headers, spread over receive queues and muxes (EX-2).
- `example_wideband`: a 1 GS/s receiver in channels over several muxes, with an overview from summaries (EX-2).
- `just bench-ethernet` and `just bench-wideband` record both cases at full speed; `bench-book` runs them (EX-2).
- Book: "Writing from many threads" explains the mux, its queue, back-pressure, order, errors and speed (BOOK-2).
- Book: the chapter opens with two short examples, threads and tasks, before the drive's case (BOOK-2).
- `just bench-book` also runs `bench-handles`; the book draws its tables from `docs/bench/handles.json` (BOOK-2).
- The example's calls table names each handle call and counts the summary blocks the mux defers (EX-3).
- Memory tapes keep their bytes in extents that never move: appending copies nothing written before (REPO-1).
- `MemTapes::drop_front` frees the oldest pieces of a memory tape of several, offsets kept; `ByteSource::start` (REPO-1).
- Fuzz target `tape-stores`: a chain on memory tapes through writes, cuts, crashes, closes, removals and drops (REPO-1).
- `just bench-chunks` also times a chain written into one memory tape, a cut per 16 chunks (REPO-1).
- A bench report names the machine's memory, and the book's machine lines say it (EX-4).
- `bench-ethernet` and `bench-wideband` time a capture into a window in memory, its triage and the bytes kept (EX-4).
- `example_capture::window`: a capture into memory chains, a triage thread each, keeping what its analyser picks (EX-4).
- `example_ethernet::ram`: a chain per port keeps the pieces around each TCP reset and logs the resets (EX-4).
- `example_wideband::ram`: a 250 MS/s receiver into memory; energy detection on summaries keeps the pieces around bursts (EX-4).
- The analyser's link sends a TCP reset in one frame of 4 million; `Link::resets` sets the rate (EX-4).

### Fixes

- `rust-version` is 1.99, the oldest Rust the WireWeaver git dependencies build with; it said 1.89 (REPO-84).
- The book shows one screenshot of a pair per scheme; Rust code has a palette in both schemes (BOOK-1).
- A resumed `TapeMux` writes no summary tree for a track its handle writes without summaries (MUX-2).
- `TapeMux::sync`, `flush` and `cut` return only once `ProgressWatch` shows their bytes and piece (READ-6).
- `ChainFollower` never hands out puts or a piece's end that a resume after a crash takes back (READ-6).

## [0.4.0] - 2026-11-22

### Breaking

- Series chunks keep their samples' flags in a flag runs column; direct writers add it with `FlagRunsBuilder` (FMT-13).
- A flagged series chunk has a `Flags` column in codec 5; earlier readers refuse its head (FMT-13).
- `EncodeError::FlagRuns` and `TrackError::FlagRuns` are new variants (FMT-13).

### Features

- `Chunk::flag_runs` and `SeriesSamples::flag_runs` read a series chunk's flag runs; `FlagRuns::spans` cuts samples by word (FMT-13).
- `SeriesSummaries::push_runs` and `SeriesLeaves::push_runs` rebuild flagged summaries from a chunk alone (FMT-13).
- A resumed `TapeMux` rebuilds series flags from the kept chunks' flag runs (WRITE-13).

- A resumed `TapeMux` rebuilds the torn piece's summary trees: it writes the bytes of an uninterrupted run (WRITE-13).
- The example records, crashes and resumes through `TapeMux` handles; `handles::record` writes one thread per source (WRITE-15).
- `TapeMux::start_resumed` starts a mux on a chain just resumed; `ww_tape_fs::mux::resume` uses it (WRITE-13).

## [0.3.1] - 2026-11-22

### Features

- New crate `ww_tape_mux`: `TapeMux` writes a chain from its own thread; producers send through handles over a byte-bounded queue (WRITE-12).
- `ww_tape_fs::mux::create` and `resume` open a mux on a directory of piece files (WRITE-12).
- `PieceChain::relay_block` and `adopt_block` pass a producer's blocks into a chain; whole chunk blocks cut by policy too (WRITE-12).
- `PieceChain::cut_policy` gives the chain's cut policy (WRITE-12).
- `ww_tape_fs::follow::ChainFollower` follows a chain another process writes, handing out only blocks that check (READ-6).
- `TrackFollower` decodes one track's items as they land; `TimeMerge` merges chains by time (READ-6).
- `TapeMux::watch` publishes the writing thread's progress for readers in its process (READ-6).
- `FileBlocks::point` and `FileBlocks::resume` continue a prefix walk on bytes read later (READ-6).
- `TapeWriter::synced_bytes` gives the piece's bytes up to the last sync (READ-6).
- `write_chunk_hashed` takes a chunk with its payload hash, computed by the producer (`columns_payload_hash`); the same bytes (WRITE-13).
- `SeriesLeaves` and `SeriesTree` split a series' summaries between producer and writing thread; `EventRuns` does it for events (WRITE-13).
- `EventsHandle` and `SeriesHandle` encode one track's chunks and summary leaves on the producer's thread (WRITE-13).
- The mux builds summary trees per track and piece and seals a quiet handle's chunk by its latency (WRITE-13).
- `ChunkSender` hashes the chunk payload on the producer's thread (WRITE-13).
- `just bench-handles` measures events and series handles on the mux against one thread writing directly, by tracks (WRITE-13).
- Every waiting call of the mux, its handles and `ProgressWatch` has an `_async` twin needing no runtime (WRITE-14).
- `ChainFollower` and `TrackFollower` gain `wait_next_async`, woken by a thread of the follower's own (WRITE-14).
- The RF example writes IQ and decoded bursts through two muxes into two chains, merged by a follower (WRITE-12).
- `EncodedPayloads::from_parts` encodes payloads given as lengths and bytes into a reused buffer; `into_columns` takes the columns (WRITE-13).
- `EventRuns::push_columns` adds items as columns of starts, ends and flags: the same runs (WRITE-13).
- `EventsHandle::push_all` takes a batch of `Event`s in one pass: the bytes of pushing them one by one (WRITE-13).
- Book: the format reference numbers its sections, adds conventions, policies, verify and caps, and draws layouts from blocks (BOOK-2).

## [0.3.0] - 2026-11-21

### Breaking

- Track and clock numbers are `TrackNum` and `ClockNum`, 1 and up, everywhere; build them with `TrackNum::new(n)` (READ-5).
- `Record::track`, `RecordRef::track` and `Block::first_track` are a `RecordTrack`; `DESCRIBE_TRACK` and `NO_CLOCK` are gone, use `RecordTrack::Definitions` (READ-5).
- `PushError::DescribeTrack` and `BlockStartError::NoClock` are gone: the types exclude them; `DescribeError::RecordTime` refuses a mismatched `RecordRef` (READ-5).
- `IndexEntry::track_number` is `number`, the raw field; `IndexEntry::track()` gives a chunk's or summary's `TrackNum` (READ-5).
- Track keys, track ids and clock keys are `TrackKey`, `TrackId` and `ClockKey`; wrap literals with `::new`, unwrap with `.get()` (READ-5).
- `StoredRelations` and `TrackFacts` hold `stored` and `monotone` as a `RelationSet`; build one with `RelationSet::from_bits` (READ-5).
- Byte sizes in `NearPolicy`, `IndexPolicy`, `CutPolicy`, `OpenOptions` and summary block caps are `Bytes<T>`, counts `Count<_, u64>` (READ-5).
- Item numbers (`first_item`, `next_item`, `end_item`, timeline and range-hash items) are `ItemNum`; counts stay `u64` (READ-5).
- Define tracks and clocks with `Definitions::define_track(TrackSpec)` and `define_clock(ClockSpec)`, which return their numbers (WRITE-11).
- `Definitions::define` and `define_all` refuse a track or clock: `DescribeError::Numbered` (WRITE-11).
- After a resume, start the definitions with `Definitions::with_numbers(resumed.numbers)` to keep each track's number (WRITE-11).
- `ww_tape_example` drops its number constants: `definitions()` returns the numbers as `DriveNumbers` (WRITE-11).

### Features

- `DefinitionsAt::track_number` finds a track's number by its id among the definitions in force (WRITE-11).

## [0.2.0] - 2026-11-21

Covers `ww_tape` 0.1.0.

### Breaking

- The finish block is the close record (kind 8, new layout): `Close`, `CloseBlock`, `write_close`, `close_len`, `close_padding` (WRITE-7).
- `FinishState` splits: `CloseReason` (`Closed`, `Aborted`) says why; a piece continues iff its close names `next` (WRITE-7).
- `TapeWriter::finish`/`finish_as` are `close`/`close_as(CloseReason)`, returning `Closed`; `PieceChain` likewise; `TapeSink::finish` is `close` (WRITE-7).
- `ChainEnd` is `Closed { reason }`, `TailCut` or `Unclosed`; `ReadError::Unfinished` is `Unclosed`; `PieceInfo::finish*` fields are `close*` (WRITE-7).
- The close record has 160 fixed bytes: previous close at 88, summary at 176, rows from 192 (WRITE-7).
- A resume of a closed piece writes on after its close; `WriteError::Ended` is gone (WRITE-7).
- A resumed closed piece closed with nothing appended writes no byte: no append head, no new close (WRITE-7).
- A resume of a piece a cut closed names it and returns `ResumeError::Continued { next }` (WRITE-7).
- `Tapes::reopen` returns a closed tape too; a chain writes on in its closed last piece (WRITE-7).
- A chain links pieces only by the `next` id a close names, never derived from the piece before (WRITE-7).
- A close whose tail is torn leaves the chain `Unclosed`, and the close before it in force (WRITE-7).
- `TapeReader::verify` returns `Verification`: whether it holds, the close checked up to and bytes unchecked; read `.holds` (WRITE-7).
- A read-only file system refuses a writer with `FsError::ReadOnly`, not `FsError::Io`; match the new variant (WRITE-7).
- A resume cuts only a torn end; damage in the bytes to cut refuses with `ResumeError::Damaged { offset }` (WRITE-7).
- A resume of a closed piece reads only its last close; an append puts its definitions again (WRITE-7).
- `BlockKind::CloseSummary` (kind 14) is new: an exhaustive match on `BlockKind` needs its arm (WRITE-7).
- `Close` gains `prev` and `summary`, `PieceSummary` `unclosed`, `Resumed` `after_close`: struct literals name them (WRITE-7).
- `TRACKS_PER_PIECE_MAX` is 493415 and `VERIFY_LISTS_MAX` 493417, one less each: the close record grew (WRITE-7).
- `ww_tape_fs::writer::resume` of a closed file writes on after its close; it returned `FsError::Exists` (WRITE-7).
- `TimesError::Corrupt { kind, what }` is `{ kind, error: ColumnError }`, the column reader's error whole (REPO-1).
- `PayloadsError::Corrupt { kind, what }` is `{ kind, error: ColumnError }`, as for the time columns (REPO-1).
- Sample codecs move to `ww_tape_codecs::samples` on scalars and lanes; `ww_tape::samples` keeps the shape-based `Samples`, `encode`, `max_encoded_len` (REPO-1).
- `SampleError` is `UnknownElement`, `BadShape` or `Column { shape, error }`, the codecs' error whole; match codec failures inside `Column` (REPO-1).
- `Sample::ELEMENT` is `Sample::SCALAR`, a `samples::Scalar`; `Element::of_scalar` and `Element::scalar_type` map between them (REPO-1).
- `Codec` and every codec id live in `ww_tape_codecs` (re-exported as `ww_tape::Codec`); `Codec::SERIES_ITEMS_MAX` is `chunk::SERIES_ITEMS_MAX` (REPO-1).
- File sinks and stores move to the crate `ww_tape_fs`: `FileSink`, `Files`, `FileSource`, `FsError`, `partial_name`, `lock_name`, `piece_name` (REPO-1).
- Path constructors are functions of `ww_tape_fs`: `writer::{create, append, resume, cut}`, `chain::{create, resume}` (REPO-1).
- `std::fs::File` is no longer a `ByteSource`: read a file through `ww_tape_fs::FileSource::open` (REPO-1).
- `TapeWriter::current_path` is `writer.sink().current_path()` (REPO-1).
- `FsError::Io` carries the file's `path`; a refused piece start is `FsError::Base`, not an `Io` error (REPO-1).
- `TapeWriter` and `PieceChain` have no default sink: write `TapeWriter<FileSink>`, `PieceChain<Files>` where a type is named (REPO-1).
- `TapeSink` has an `Error` type; `WriteError<E>` carries it in `WriteError::Sink`, and `FsError` or `MemError` the store's refusals (REPO-1).
- `SinkFactory` is `Tapes`, keyed by `Tapes::Key` and `key_of(seq)`: `Files::new(dir)`, `Files::file(path)`, `MemTapes<K = u64>` (REPO-1).
- `PieceChain::create_on` and `resume_on` take no path; `finished` and `finish` return `ChainPiece { tape, piece }` (REPO-1).
- `Finished` and `TapeSink` lose `path`; `FileSink::path` and `current_path` stay; `MemSink::new()` takes no name (REPO-1).
- `PieceFiles` is `PieceTapes`, `ChainOptions::files` is `tapes`; a missing piece to resume is `ResumeError::NoPiece` (REPO-1).
- `WriteError` groups refused input in `WriteError::Input(InputError)` and refused resumes in `WriteError::Resume(ResumeError)` (REPO-1).
- `Block::summary` is gone: `Block::summary_head` gives a summary block's head, `Summary::of_block` its nodes (REPO-1).
- Summary builders return `BuildError`, which wraps `SummaryError`; `SummaryError` loses `Scale`, `Series` and `PartialFrame` (REPO-1).
- Summary nodes and builders move to the crate `ww_tape_summary`, which re-exports the head types: import summaries from it (REPO-1).
- `WriterOptions` gains `clock`: intervals are read from a `ClockRef`; a struct literal adds `clock: ClockRef::default()` (REPO-1).
- `verify` and `track_entries` refuse a monotone relation decreasing across chunks without a break: `ReadError::RelationOrder` (FMT-11).
- `IndexEntry` gains `relation_break`; an events chunk block takes header flag `FLAG_RELATION_BREAK` from callers (FMT-11).
- A chain carries at most `HEAD_TRACKS_MAX` tracks into a piece head; a track past it is refused (`InputError::TooManyCarried`) (WRITE-6).
- `EventTimes`, `Starts` and `RelationColumn` are `Clone`, not `Copy`: a salvaged column keeps its group verdicts (CODEC-2).
- A chunk or summary whose head names its track under another id than the definition's is refused (`DescribeError::TrackId`) (WRITE-6).
- A piece takes data of at most `TRACKS_PER_PIECE_MAX` tracks, so its finish fits a block (`InputError::TooManyTracks`) (WRITE-6).
- `cut_in_place` returns `CutError`: a refused cut hands the writer back (`CutError::writer`); it was dropped (WRITE-6).
- A resume whose look for good blocks ends before the bytes do refuses (`ResumeError::LookSpent`), never cuts (WRITE-6).
- A resume refuses bytes whose content-hash walk spent its miss budget (`ResumeError::HashWalkSpent`): appended blocks wouldn't verify (WRITE-6).
- A relation name is at most `RELATION_NAME_MAX` (64) bytes; a longer one is refused (`DescribeError::RelationName`) (FMT-11).
- `cut_in_place` refuses a sink of one piece (`NAME.partial`, `MemSink::new`): `TapeSink::holds_pieces` (WRITE-6).
- `DescribeError::RelationDecrease`: a monotone relation's value below the track's newest, across chunks, cuts and resumes, is refused (FMT-11).
- `DescribeError::RelationUnread`: a chunk is refused when its track's newest monotone value is in a chunk that doesn't read (FMT-11).
- `DescribeError::RelationColumnRead`: a relation column that doesn't read for every item is refused, not written (FMT-11).
- `ChainOptions` gains `tapes`; `Finished` gains `start` and `tracks`; `Tapes` has `create_whole` and `open_whole` (WRITE-6).
- Format: piece head rows carry the incomplete mark at byte 12 (`TrackStart::incomplete`); later finish rows keep it (WRITE-6).
- Format: a finish row's flags mark a track hash incomplete (`TrackRange::incomplete`) after a resume kept unread units (WRITE-6).
- Format: the content hash takes each chunk payload by its BLAKE3 hash; goldens, seeds and figures rewritten (WRITE-6).
- Format: index entries are 120 B, a chunk's unit hash at 88; track hashes chain over unit hashes (WRITE-6).
- `IndexEntry` gains `unit`; `TrackHash::chunk` and `record` fold unit hashes (`TrackHash::then`) (WRITE-6).
- `TrackStart` gains `owner` and `hash`, `TrackRange` gains `owner`, `hash` and `records`; tracks key by id and owner (WRITE-6).
- Format: `TrackDef` gains `relations` (read both ways); FMT-11's unreleased `parent`, `context` and `entity_key` are gone (FMT-11).
- Format: a relation column starts with its item count (u32), checked against the chunk's; both codecs (FMT-11).
- Format: column kind 8 holds a relation's values; index entry bytes 72..88 a chunk's range, flag bit 1 (FMT-11).
- `ColumnKind::Relation`, `IndexEntry::range`, `TrackFacts` `stored`/`monotone`/`range`; `DescribeError::RelationColumns`, `RelationNotBuilt` (FMT-11).
- `Durations::parse` takes the column kind it reads (FMT-11).
- Format: piece head `Integrity` (byte 146), chunk `FLAG_PAYLOAD_UNCHECKED`, entry `ENTRY_UNHASHED`; written full, others refused (WRITE-6).
- `write_index` refuses a final index whose track lists overlapping blocks, as every reader refuses it (WRITE-6).
- `TapeReader::entries` and `track_entries` refuse overlapping or repeated entries of checkpoints and scans too (READ-4).
- `RangeHash` gains `skipped`; `ReadError` gains `Overlap`: a track's chunks folded by `range_hash` must not overlap (WRITE-6).
- `PieceInfo` gains `head_error`, `PieceSummary` gains `head` (`HeadStatus`), `ChainReport` gains `refused` (WRITE-6).
- `ChainLink` gains `HeadLost`, `HeadStatus` has `Lost`: a piece whose head is lost links one way (WRITE-6).
- `RelationColumn::read` takes the track's `StoredRelations`; `RelationColumn::salvage`, `is_suspect`, `suspect_items` are new (FMT-11).
- Format: a series chunk head carries its grid and scale; series goldens rewritten, old v1 series files don't read (FMT-10).
- `SeriesSegment` records are gone: a series track has no records, takes `TrackRepeat::Stream`; put a `SeriesGrid` in `ChunkHead::grid` (FMT-10).
- `SeriesTimeline` is built from chunk heads (`from_chunks`, `push_chunk`); `from_records`, `check_chunk`, `chunk_ticks` are gone (FMT-10).
- `SeriesSummaries::segment` is `set_grid`; `SeriesStart::segment` is `grid`; `SeriesDef::first_segment` is `first_grid` (FMT-10).
- `chunk_len` and `chunk_head_len` take the `ChunkHead`; `TrackFacts::events` is `period` (FMT-10).
- A new series grid starts more than a period after the chunk before (`series::is_gap`), else `SeriesError::GridTooClose` (FMT-10).
- `SeriesTimeline::from_chunks` sorts heads by first sample: n log n in any order (FMT-10).
- `TapeWriter::write_chunk`, `write_block` and `adopt_block`, and `PieceChain::write_chunk`, return where the block landed (`Placed`, `ChunkPlaced`) (WRITE-3).
- Format version 1: definitions are records on track 0; `BlockKind::Describe` is gone, kind 2 reserved (FMT-9).
- `FLAG_SET_FIRST`, `FLAG_SET_LAST` and `FLAG_COPY` are gone; `FLAG_REPEAT` marks blocks of puts and copies (FMT-9).
- `WriterOptions` carries `layout` and `producer`, written at each piece head and checked by a resume (FMT-9).
- A caller's block of definitions is refused (`DescribeError::DefinitionBlock`); relay a producer's puts with `put_block` (FMT-9).
- `TrackDef::sticky` is `TrackDef::repeat`; a caller's records on a state track are refused, put them instead (FMT-9).
- `DescribeSet`, `DescribeBlocks` and `describe_set` are gone: look definitions up with `TapeReader::definitions_at` (FMT-9).
- `WriterOptions` takes `near` in place of `describe_repeat`; nothing is repeated by size or at the finish (FMT-9).
- `IndexEntry` gains `repeat` and `second`; each state record gets an entry under `STATE_TRACK_ID` (FMT-9).
- `Finish::describe` is gone, its offset 88 reserved; a resume keeps every good block and takes definitions per call (FMT-9).
- `defer_block` puts a block's definitions when deferred; it is placed within `DEFER_WINDOW` (FMT-9).
- `put_block` refuses a definition other than the one held (`DescribeError::NotHeld`): relay with `relay_block` (FMT-9).
- `set_index_policy` returns a `Result`, refusing a cap below `HEAD_ENTRIES` (FMT-9).
- Finished pieces end on 4 KiB: the finish block carries zero padding, stated at offset 172; `write_finish` takes `padding` (FMT-8).
- `ChainOptions` is `{ writer: WriterOptions, cut: CutPolicy }`; `TapeWriter` and `PieceChain` are generic over their sink, files by default (WRITE-2).
- `TapeReader::describe_set` returns `DescribeBlocks`: the newest whole set, not the first, plus additions and lost blocks (WRITE-2).
- Writers place checkpoints and describe copies after deferred blocks too, never inside an open describe set (WRITE-2).
- A third describe copy follows a piece's first checkpoint; `WriteError` gains `Read`, `Ended`, `Describe` and `Layout` (WRITE-2).
- `bitpack::read`, `pack`, `unpack_u32[_with]`, `unpack_u64` and `decode_line[_with]` are gone: use `bitpack::Width`'s methods (READ-2).
- `EventTimes::read` refuses an events chunk of more than `times::ITEMS_MAX` (16 Mi) items; `TimesError` gains `Bound` (READ-2).
- `TapeReader::entries` and `track_entries` refuse index entries naming blocks past the piece: `IndexError::BadEntries` (READ-2).
- `Samples::group_bytes` returns an `Option`, None past the last group; `SampleError` gains `Bound` (READ-2).
- `max_encoded_len` refuses a grouped column of 4 GiB or more with `BadShape` (READ-2).
- `SummaryHead::node_items` returns an `Option`, None past the last node; `SummaryError` gains `Bound` (READ-2).
- `ChunkHeadError` and `IndexError` gain `Bound`; `IndexEntry::of_chunk` and `IndexBlock::entry_offset` return an `Option` (READ-2).
- `write_index` refuses an entry that names no block; `ReadError` gains `NoPiece` for a piece number past the last (READ-2).
- `CodeError` gains `TooLong`: a stored body past `MAX_BLOCK_LEN` is refused instead of written (READ-2).
- `BlockBuf` no longer derives `PartialEq`; it compares bytes (READ-2).
- `BlockWriter::new` returns `Result<_, BlockStartError>`; `push` / `push_with` return `PushError` (full, describe track, unknown clock) (READ-2).
- `TapeWriter::set_alignment` and `set_session` return a `Result`; `WriteError` gains `Alignment` and `Session` (READ-2).
- `chunk_padding` returns `Option<usize>`, `ChunkWriter::column_mut` an `Option`; `IndexEntry::decode` takes `&[u8; ENTRY_LEN]` (READ-2).
- `SeriesSummaries::push` refuses partial frames with `SummaryError::PartialFrame`; `DescribeError` gains `Start` and `Push` (READ-2).
- Every error enum is `#[non_exhaustive]`: match with a `_` arm (READ-2).
- `Codec::GORILLA`, `CHIMP`, `FLOAT_DELTA`, `FLOAT_DELTA2` and `XOR_GROUP` are gone; ids 24, 25, 34, 35 are reserved and refused (READ-2).
- Describe sets mark their first and last block (`FLAG_SET_FIRST`, `FLAG_SET_LAST`); only a whole set counts as one (FMT-7).
- `PieceChain::create_on` takes the chain number: each chain of an owner gets its own piece ids and session tag (FMT-7).
- `PieceId::first` is `first_of(owner, 0)`: its bytes change; `PieceId::first_of` names the first piece of each chain (FMT-7).
- `Block::records` of an lz4-coded body gives `BlockError::Coded`: read the records of `Block::decode` (FMT-7).
- `PieceHead` gains `prev_session`: the session before the piece head on the medium, piece head bytes 92..96 (FMT-7).
- Within a session a describe block is in seq order unless marked a copy; `FileError` gains `Replaced` (FMT-7).
- `OpenOptions` gains `medium`, `start` and `layout`; `PieceInfo` gains `gaps` and `replaced` (FMT-7).
- `Layout` gains `gap_max` and `resume_align`, its fields are `Bytes<u32>`; `FileError` gains `Gap` and `Stale`, `Cut` gains `Stale` (FMT-7).
- `TrackDef` gains `keys: RefVec<KeySegment>`, the keys of keyed arrays on its path (FMT-5).
- `summary_len` returns a `Result`; `StatColumn::value` is `get`, None past the end; `SeriesSummaries::pending` returns `SeriesNode`s (SUM-2).
- `DescribeSet::insert` refuses a series track that isn't sticky or names an item type: `DescribeError::Kind` (FMT-6).
- `TapeWriter::finish` returns `Finished` and ends the file with a final index, describe backup, finish and tail block (FMT-4).
- `EndMode::NextStart` chunks have no ends column: the last item ends at the head's latest end (CODEC-2).
- `BlockError` gains `Summary` for a bad summary block head or body (SUM-1).
- `WriteError` gains `Block` and `Chunk`; `Describe` gains `Layout`, which takes variant 6 (FMT-3).
- `BlockKind::Data` is `BlockKind::Records`; `Producer` has only its name: `wall_ns_at_zero` is a wall clock and a `ClockMap` (FMT-2).
- `TrackDef` names its `clock`, carries `dimensions` (part of its identity, `track_id`) and an optional item type `item` (FMT-2).
- `Recovery::Resync` reports two blocks of one seq with other bytes as `FileError::Conflict`, both named (WRITE-6).
- `Recovery::Resync` remembers the last `RESYNC_SEQS_MAX` (65536) data blocks; one of their ids with other bytes is `FileError::Conflict` (WRITE-6).
- `verify` holds only when the final index and the walk are the same set, read in bounded memory (READ-3).
- A resume refuses (`ResumeError::GoodBlockAfterCut`) where a session block follows an early finish, tail or final index (WRITE-6).
- `create` refuses a `.partial` with bytes (`FsError::Exists`); a `.partial` renamed before its lock gets `FsError::Replaced` (WRITE-6).
- A caller's block with flags its kind doesn't take is refused (`InputError::Flags`); records need a coded body (WRITE-4).
- A resume refuses to cut good blocks behind unreadable bytes (`ResumeError::GoodBlockAfterCut`); only a torn end goes (WRITE-6).
- Resuming a finished piece cuts junk after its tail, renames the file and returns `WriteError::Ended` (WRITE-6).
- One writer per file: sinks lock, so a second gets `FsError::Locked` or `MemError::Locked` (WRITE-6).
- Format: piece head rows (96 B) and finish rows (136 B) carry owner, track hash and row length (WRITE-6).
- Records, puts and events chunks on a series track are refused (`DescribeError::WrongKind`), as are series chunks off-grid (FMT-10).
- `write_describe` is gone: pass `Definitions` to each write; data on an unheld track is refused (FMT-9).
- Repository: ww_tape, ww_tape_fuzz and ww_tape_benchmarks live in vhrdtech/ww_tape; take ww_tape by git from there, not from wire_weaver (REPO-1).
- Feature `bundle` is gone, and with it the dependency on `ww_self`: `name_path`, `key_in_bundle` and `NamePathError` are in `ww_tape_bundle` (REPO-1).
- Header 24..28: session tag; 28..32: head CRC; chunk offsets move to 32..36 (FMT-7).
- Block makers take a `BlockId`; `set_seq` is `set_id`; `DescribeSet::write_blocks` counts a `&mut BlockId` (FMT-7).
- `track_key` and `clock_key` hash `Segment` paths; `api_root_id` takes only the crate name (FMT-5).
- Series summary blocks state their scale (head bytes 52..54, `Magnitude` after the head); `SeriesStart` takes `segment`, not `first_tick` (SUM-2).
- `TrackDef` gains `kind: TrackKind`, events (with ends and flags) or a series; plain records take `TrackKind::Events(EventsDef::INSTANTS)` (FMT-6).
- Header 24..32: chunk payload offset and head CRC; a bad chunk head is `BlockError::Chunk` (FMT-3).
- Format version 2: record times are signed i64 ticks of the track's clock, read with `Record::at` (FMT-2).
- Time deltas coded per clock after a clock table; header 24..32 reserved; `Block::t_base` gone (FMT-2).
- `BlockWriter::new` takes the block's clocks; `push` and `push_with` take a `ClockTime`; describe records use `push_describe` and `push_describe_with` (FMT-2).
- `TRACKS_PER_PIECE_MAX` is 466430 and `VERIFY_LISTS_MAX` 466432: a close holds room for `REMOVED_PIECES_MAX` removed rows (WRITE-8).
- `write_close` takes `(tracks, removed)`; `close_len` and `close_padding` take a removed count (WRITE-8).
- `PieceSummary` is `Clone`, not `Copy`, and gains `removed`; `ChainReport` gains `head_removed` and `removed`; `PieceInfo` gains `removed` (WRITE-8).
- `ChainLink::Removed` and `InputError::Removed` are new: an exhaustive match needs their arms (WRITE-8).
- The close record states removed-piece rows: row length (56) at offset 36, count at 188, rows after the tracks (WRITE-8).
- Cuts put the next head's track definitions: `cut_on`, `cut_with`, `cut_in_place`, `cut_now`, `writer::cut` take `defs` (WRITE-9).
- `cut_on` and `cut_with` return `CutError`; a cut refused before the piece ends hands the writer back (WRITE-9).
- `TrackStart` gains `not_carried`, piece head row flag bit 1; builds before it refuse such a head (WRITE-9).
- `DefinitionsAt` gains `not_carried`: head rows whose definition the piece lacks; `Closed::not_carried` counts them (WRITE-9).
- `TapeWriter::want` names the next data's tracks; the next cut carries their definitions first (WRITE-9).
- `InputError::CarriedEntries` refuses a call whose definitions fit no piece, before any cut; cuts never refuse for them (WRITE-9).
- Cut pieces' bytes change: carried definitions follow the head; golden `v1-index.hex` rewritten, older files read unchanged (WRITE-9).
- A state put gives its track close and head rows; past the track caps it is refused (`TooManyTracks`, `TooManyCarried`) (WRITE-9).
- A cut carries each state track's newest item beside its definition; golden `v1-carried-state.hex`, older files read unchanged (WRITE-9).
- `NearPolicy` gains `kept_bytes_max` and `Closed` gains `states_unknown`: struct literals name them (WRITE-9).
- Writers copy the layout and the producer like definitions; golden `v1-append.hex` rewritten, older files read unchanged (WRITE-10).
- `TrackDef`'s `api`, `bundle`, `path`, `keys` and `item` move into `items: Items::WireWeaver { .. }`; files written before don't read (FMT-12).
- A series' items are `Items::Numbers`; `SeriesDef` drops `sample` and `shape` for `channels`; older series don't read (FMT-12).
- `SeriesDef::of` takes no sample type; `Items::numbers::<V>(unit)` gives a series track its items (FMT-12).
- `SampleShape` holds an `ElementDesc` and plain `channels`, encodes no more, and `TrackDef::series_shape` builds it (FMT-12).
- `Element::LEAVES`, `SampleError::UnknownElement` and `Element`'s wire form are gone; a described element replaces them (FMT-12).
- Codecs take a `Lane` (scalar, bits, bit order, float layout) where they took a `Scalar`: pass `Lane::of(scalar)` (FMT-12).
- `SeriesValue::ELEMENT` and `Layout::Series::element` are `ElementDesc`s; `ww_tape_summary::Scalar::TYPE` is `SCALAR` (FMT-12).
- A new file is created under its final name: no `NAME.partial`, no rename at close; `partial_name` is gone (FS-1).
- Read a file's state from its close and tail, never its name; `Files::closed` returns any file there (FS-1).
- `writer::create` refuses any file there, an empty one too, with `FsError::Exists`: resume it instead (FS-1).
- The lock is the kernel's on the open file: `NAME.lock`, `lock_name` and `LOCK_TRIES_MAX` are gone (FS-1).
- `FsError::Replaced` and `FileSink::current_path` are gone: use `FileSink::path` (FS-1).

### Features

- Book: the footer shows the crate version, commit and build time, and how long ago that was (BOOK-2).
- Book: tables keep code whole; snippets are dedented, with a collapsible of the example items they use (BOOK-2).
- `FileSink::warning` returns an `FsWarning` naming a network or user-space file system (NFS, SMB, FUSE) (FS-1).
- A fork handler keeps a file sink's lock out of a child process forked meanwhile (FS-1).
- Book: "Sizes and speeds" draws every chart and table from bench reports; `just bench-book` reruns them (BOOK-2).
- `just bench-drive` measures the drive's hour at full scale: bytes by block kind, bytes per item, time to record (BOOK-3).
- Every bench takes `--json FILE`, `--color`, `--version` and completion; tables carry the machine and load average (REPO-85).
- Bench reports name the host, build profile, jobs and commit; `just bench-book` refuses a dirty tree (REPO-85).
- Book: a test fails when "Sizes and speeds" writes a number no bench report holds (BOOK-2).
- Book: "Sizes and speeds" measures the RF capture on one core and the writer's heap per piece (BOOK-2).
- Book: "Sizes and speeds" records the RF capture into a chain on disk; `just bench-book` runs it (BOOK-2).
- `just bench-carried` takes the shared bench options; the carried definitions page draws its tables from its report (REPO-85).
- `just bench-memory`, `just bench-rf-core` and `just bench-rf-chain` take the shared bench options and write reports (REPO-85).
- `just bench-event-times` compares event time codecs on six workloads, journal included; it was outside the repository (CODEC-2).
- `just bench-summaries` adds the kernels against one statistic at a time, per kernel the CPU runs (SUM-3).
- `just bench-starts` and `just bench-relations` run the starts column and relation benches (REPO-85).
- Book: four data figures are eventfull screenshots, light and dark, copied by `just book-shots` (BOOK-2).
- Book: the chapter "When the power fails" replaces "Resuming a writer", its figures drawn from a real crash (BOOK-2).
- Book: six parts in reading order, a stub per chapter not yet written, and a glossary of 90 terms (BOOK-2).
- Book: each page shows its reading level, basic, advanced or nomicon; "For writers" states the style (BOOK-2).
- Book: a page's `rust` blocks run as doctests; longer code is included from tests (BOOK-2).
- Book: glossary terms and code links show cards on hover; a stale term or item fails `just book-check` (BOOK-2).
- Book: Part I, "Tapes" and "A first tape", with three new figures, two drawn from the drive (BOOK-2).
- `ww_tape_example --bin first_tape` writes the drive's first minute to a file, then lists its tracks (BOOK-3).
- Book: Part II, how a tape is built: tracks, clocks, blocks, definitions and state, anatomy of a piece (BOOK-2).
- Book: Part II's figures: records against a chunk, clock map, checkpoints drawn from the drive; four drawn by hand (BOOK-2).
- `cargo run -p ww_tape_example` also prints the first piece's blocks by kind, its structure share and its mode puts (BOOK-3).
- `ww_tape_example` damages the last piece three ways and writes the run onto a raw card over an earlier run (BOOK-3).
- Book: Part V's figures: Prefix against Resync, three loss cases, checksums and gap probes (BOOK-2).
- Book: "When bytes go bad": the checks, a flipped bit costing one segment, Prefix and Resync (BOOK-2).
- Book: "Where the data ends on a raw card": sessions, stale data, gaps, duplicates, on the drive's card (BOOK-2).
- Book: the appendix "Lessons from tape and flash" names the sources of the raw media rules (BOOK-2).
- Book: chapters open with their subject and question; the drive is an example, not a story (BOOK-2).
- Book: ww_tape is host-side; logring is the store for firmware; `just bench-memory` measures the writer's heap (BOOK-2).
- Book: events payloads are shrink_wrap values, series samples numbers in columns; glossary adds "WireWeaver value" (BOOK-2).
- Book: the front page is a landing page; the new "What a tape holds" page holds the details (BOOK-2).
- Book: sizes are rounded where precision does not matter; tests check the rounded text (BOOK-2).
- Book: Parts I and II in the new tone: no scenes, rounded numbers, a chain's links stated exactly (BOOK-2).
- `ww_tape_example::parts` counts a piece's blocks by part, as "Anatomy of a piece" names them (BOOK-3).
- Book: Part V in the new tone: rounded sizes, the carried mode and layout copies after lost sectors (BOOK-2).
- `ww_tape_example::Damage::mode_unknown` lists the chunks where a damaged piece has no mode in force (BOOK-3).
- `ww_tape_example::fault`: Part IV's program finds the fault at minute 52 and counts each step's bytes (BOOK-3).
- `ww_tape_example::rf`: an RF capture, ComplexI16 IQ at 20 MS/s, one piece a minute (BOOK-3).
- `ww_tape_benchmarks --bin rf_core` and `--bin rf_chain`: the RF capture's writer, reader and a chain of files (BOOK-3).
- Book: Part IV, reading: open, find, state, events, checks and range hashes, series, summaries, on the drive's fault (BOOK-2).
- Book: Part IV's figures: index entries a query reads, summary tree, autoranging scales; three drawn by hand (BOOK-2).
- `ww_tape_example::writing`: Part III's numbers: calls and blocks, alignment, codecs, sync loss, the cut, retention, a relay (BOOK-3).
- Book: Part III's figures from the drive: alignment gaps, a linear and a delta group, sync loss, a cut (BOOK-2).
- Book: Part III, writing: the writer, columns, files and syncing, pieces and chains, live feeds (BOOK-2).
- Book: event times and samples get a page each; samples compare fixed point with ALP (BOOK-2).
- Book: why a chain, renamed pieces still chaining, what aligned files are for, a nominal series rate (BOOK-2).
- `TapeWriter::close_with_summary` places a close summary (kind 14) the close names; `TapeReader::close_summary` reads it (WRITE-7).
- `TapeReader::unclosed` names the bytes no close covers; `TapeReader::closed_entries` lists only blocks the close in force covers (WRITE-7).
- A piece closes more than once: an append head after the tail, a chained close hash, `TapeReader::closes` (WRITE-7).
- Readers take the last close with a whole tail; bytes after it are an unclosed tail, never damage (WRITE-7).
- Fuzz target `tape-reclose`: a piece closed several times, its last append torn and mutated, read and resumed (WRITE-7).
- `SummaryHead::read` and `Summary::read` refuse bytes of another magic, version, kind or length: `SummaryError::NotSummary` (REPO-1).
- `SummaryHead::read` also returns the block's node count (REPO-1).
- `Placed::unit` and `ChunkPlaced::unit`: the chunk's unit hash as the writer states it in the index entry (WRITE-6).
- `TapeWriter::append_on` appends a new session to the bytes already in any sink, such as a reopened memory tape (REPO-1).
- `Clock`, `ClockRef` and `SystemClock`: a writer's sync, checkpoint and cut intervals run on an injected clock (REPO-1).
- `ww_tape_codecs`: bit packing, CRC-32C, varints, lz4 and summary kernels as a crate; `ww_tape` re-exports them (REPO-1).
- `TapeReader::relation_breaks`: the chunks where a track's monotone relations start again, by piece and entry (FMT-11).
- `TapeWriter::accept_relation_break`: the caller goes on past an unread monotone relation from its own value (FMT-11).
- Format: header flag bit 4 and entry flag bit 3 mark a relation break (`FLAG_RELATION_BREAK`, `IndexEntry::relation_break`) (FMT-11).
- `RangeHash::stated`: chunks folded by the unit hash their entry states, which only `verify` proves (READ-3).
- `TrackDef::owner`: opaque 32 bytes outside the identity telling apart tracks of several owners in one file (WRITE-6).
- A running hash per track (`TrackHash`), alike alone or interleaved, in one piece or many; `Finished::tracks` reports it (WRITE-6).
- `TapeReader::range_hash`: the hash of a track's whole chunks over an item range, from the index alone (WRITE-6).
- Track relations: per-item values, an explicit target (run, track id) and an index per relation, checked alone (FMT-11).
- Relation columns (`EncodedRelation`, `RelationColumn`): get, range, lower bound on values that never decrease (FMT-11).
- A range relation's smallest and largest value per chunk in its index entry (`IndexEntry::range`) (FMT-11).
- Block kinds 11 and 12 reserved for relation postings and dictionaries (`BlockKind::POSTINGS`, `DICTIONARY`) (FMT-11).
- Bench `relations`: column bytes, encode, read, lower bound, `write_chunk` with relation columns (FMT-11).
- `MemTapes::remove` takes a finished piece out; readers keep their bytes, and an unfinished piece is `WriteError::Unfinished` (WRITE-5).
- One CRC-32C everywhere; SSE4.2/ARMv8 hardware kernels cut `write_chunk`'s CRC from 237 to 89 µs/MiB (CODEC-5).
- `just bench-chunks`: ns per 1 MiB series chunk the writer spends, its parts, and a timeline's cost (WRITE-4).
- `IndexPolicy::state_entries_max` caps a piece's state entries (`IndexError::StateEntries`); `PieceChain` cuts when it is reached (FMT-9).
- `api()`: the crate's `FullVersion`, to find its bundle in `wire_weaver_snapshots` (FMT-9).
- `Definitions`: the application holds its definitions and passes them with each write; it reports `len` and `bytes` (FMT-9).
- `TapeWriter::put` and `put_item`: state items written unless the same item lies within the track's `near` (FMT-9).
- The writer puts the definitions a block needs before it, and a copy at a use `NearPolicy::copy_spacing` on (FMT-9).
- `FLAG_WITH_NEXT` marks puts belonging with the next block; a resume drops trailing ones for byte-equal pieces (FMT-9).
- `TapeWriter::relay_block` passes on a live producer's stream; `writer::near::Near` and `Rule` are public (FMT-9).
- `TapeWriter::put_block`: a producer's block of puts is put on the tape by the writer's own near rule (FMT-9).
- `TapeReader::state_at`, `item_by_hash`, `definitions_at` and `state_entries`: state lookups by index entry, damage listed (FMT-9).
- `Slot`, `ItemHash` (BLAKE3-128), `StatePolicy`, `TrackRepeat::State`: what identifies and repeats a state item (FMT-9).
- `TapeWriter::put_work` (`PutWork`): bytes puts hashed and copied; `Definitions::held` shares an item and its hash (FMT-9).
- `SeriesSummaries::push` keeps every statistic in one pass, integers up to 32 bits through AVX-512, AVX2 or portable kernels (SUM-3).
- `TapeWriter::resume_on` and `PieceChain::resume_on` reopen a crashed piece; it finishes with an uninterrupted write's bytes (WRITE-2).
- `PieceChain::cut_due`, `finish_as` and `TapeWriter::chunks`, `cut_with`, `cut_on`, `create_on` (WRITE-2).
- A resume refuses options whose alignment contradicts the piece's described layout; `TapeWriter::options`, `Resumed::layout` (WRITE-2).
- Describe additions: `FLAG_SET_ADD`, `DescribeSet::write_addition`, `read_blocks`, `write_describe`; copies carry the merged set (WRITE-2).
- The crate docs list every cap in one table; new cap `summary::LEVEL_MAX` (READ-2).
- `bitpack::Width`, checked once, and `BitpackError`: pack, unpack and decode without a per-value width check (READ-2).
- No panic, unchecked arithmetic or unchecked cast on file bytes: clippy's panic-class lints deny them (READ-2).
- `TapeWriter::adopt_block`: a producer's block in the writer's session, seq gaps kept; a raw-medium piece is one session (FMT-7).
- `TapeWriter` copies the describe set after a piece's first data block; `TapeReader::describe_set` takes the next good copy (FMT-7).
- `EventRecord`: an events track's record item, duration and flags as its `EventsDef` says, then the payload (FMT-7).
- Header flag `FLAG_BODY_CODED`: records and describe bodies coded stored or lz4 (`code_body`, `BodyCodec`, `Block::decode`), off by default (FMT-7).
- The same (session, seq) twice is a duplicate, not a cut: same bytes dropped, other bytes the later wins (FMT-7).
- Header flag `FLAG_COPY` marks describe copies a writer makes; `Block::flags`, `is_copy`, `crc`; `mark_copy` (FMT-7).
- `TapeReader` keeps to sessions and reads past gaps (`PieceInfo::gaps`); `OpenOptions::medium` walks a raw medium forward from `start` (FMT-7).
- `Medium` (`File`, `Raw`), `FileBlocks::on`, `starting_at`, `with_layout`; `Layout::on_sd_card`, `on_raw_nand` (FMT-7).
- Blank is 0x00 or 0xFF: `is_blank`; `FileBlocks` and `TapeReader` take either after the last block as the end (FMT-7).
- `Codec::ALP` (26): lossless floats as decimals stored as bit-packed integers, or front bits through a dictionary; `samples::ALP_GROUP` (CODEC-4).
- `track_key` hashes a name path; `name_path` and `key_in_bundle` build it from an API bundle in `ww_tape_bundle` (FMT-5).
- Series summaries across prefix changes: nodes at their common scale, exact min and max; `SeriesSummaries::segment`, `SeriesNode::merge` (SUM-2).
- `SeriesDef`: sample type by `TypeRef`, element and channels, exact period, scale, summaries, media stream; `SeriesValue` derives them from `Fixed` (FMT-6).
- `SeriesSegment` records (first index, time grid, scale) and `SeriesTimeline`: ticks, scales and chunk checks, damaged records refused (FMT-6).
- Golden file `golden/v2-series.hex`; fuzz target `tape-series` (FMT-6).
- Summary blocks (`BlockKind::Summary`, kind 6): event item tree (`EventTree`) and mergeable series summaries (`SeriesSummaries`), read in place (SUM-1).
- `SeriesSummarySpec`, `SeriesStats`, `ClipRange`: a series track's summary declaration as shrink_wrap types (SUM-1).
- Index blocks (kind 7): checkpoints with a back chain every 4 MiB (`IndexPolicy`), a final index sorted by track (FMT-4).
- Finish (kind 8) with BLAKE3 content hash and per-track ranges, fixed-size tail (kind 9) found from the file's end (FMT-4).
- Tape pieces: piece head (kind 10), `TapeWriter::cut_with`, `PieceChain` cutting by size, chunks or time, `check_chain` (WRITE-1).
- `TapeReader` over a `ByteSource` (slice, `Vec`, `File`): pieces from tails, checkpoints or a bounded scan; builds for wasm32 (READ-1).
- The writer repeats the newest describe blocks about every 128 MiB and in each piece's head and backup (WRITE-1).
- `TapeWriter::defer_block` refuses structural blocks; `set_seq` rewrites an index block's head CRC (FMT-4).
- Golden file `golden/v2-index.hex`; fuzz target `tape-index` (FMT-4, READ-1).
- `EventTimes` reads a chunk's times in place: get, lower bound, last at or before, iteration both ways, group decode (CODEC-2).
- `EventTimes::salvage`: a damaged chunk's group records checked one by one, only a bad group's items suspect (CODEC-2).
- `Element` and `SampleShape`: what a series column holds, element codes 0 to 12 (CODEC-1).
- `Samples` reads a sample column in place and decodes any range; `samples::encode`, `max_encoded_len` (CODEC-1).
- Raw device sample codecs: `Codec::BIG_ENDIAN`, `PACKED10/12/24_LSB/MSB`, converted on read (CODEC-1).
- Lossless float codecs `Codec::GORILLA` and `CHIMP`, groups of 1024 samples that decode alone (CODEC-1).
- Delta codecs `Codec::DELTA`, `DELTA2`, `FLOAT_DELTA`, `FLOAT_DELTA2`: bit-packed per group of 128 (CODEC-1).
- `Codec::LZ4` payload columns through `lz4_flex` (`ww_tape::lz4`) (CODEC-1).
- Golden file `golden/v2-samples.hex` and fuzz target `tape-samples` (CODEC-1).
- `bitpack`: groups of 128 values at one width, read in place; AVX-512, AVX2 and NEON unpack kernels (CODEC-2).
- `payloads`: an events chunk's payload lengths, bit-packed per group, and payloads, raw or lz4 when smaller (CODEC-3).
- `Payloads::salvage`: a damaged chunk's payloads read item by item, only damaged ones marked suspect (CODEC-3).
- `Payloads::iter`: every item's payload and suspicion in order, each group's lengths unpacked once (CODEC-3).
- Golden file `golden/v2-payloads.hex` and fuzz target `tape-payloads` (CODEC-3).
- `Lz4Error` implements `Display` and `core::error::Error`; payload errors name it as their source (CODEC-3).
- `Describe::Layout` and `TapeWriter::set_alignment`: chunk payloads on 4 KiB boundaries, deferred blocks filling the gaps (FMT-3).
- `set_seq` renumbers a block; `BlockKind::Parity` reserved, not written (FMT-3).
- `Describe::Clock` (`ClockDef`: number, key, exact rate and resolution as `Magnitude`, `ClockOrigin`, label), `clock_key`, `UNIX_CLOCK_KEY` (FMT-2).
- `Describe::Map`: `ClockMap` of `MapSegment`s, slope an exact_units `Ratio64`, error bound; `MapSegment::map` takes a `Rounding` (FMT-2).
- `Describe::Item`: any wire_weaver value by `TypeRef` (bundle hash, crate, type path) (FMT-2).
- `DescribeSet`: describe records in canonical order (`Describe::rank`), written as describe blocks with sticky records; same input, same bytes (FMT-2).
- `DescribeSet` refuses a clock resolution under one tick and a sticky record off its track's clock (FMT-2).
- `ClockDef.rate` is a `ClockRate` (`MagnitudeOf<Per<Tick, Second>>`), `resolution` a `ClockResolution` (`MagnitudeOf<Second>`): same bytes (FMT-2).
- `ClockOrigin::Epoch`: a counter's next epoch, linked by an exact offset map to the previous epoch's clock (FMT-2).
- A `ClockMap` must increase strictly across its segments, checked on decode and by `DescribeSet` (FMT-2).
- Golden file `golden/v2.hex` and a test that two writes of the same input are byte-identical (FMT-2).
- First version (FMT-1): tape blocks, the generic unit of records for live feeds and log files.
- A record is a `uvar` track, an `ivar` time delta, a `uvar` length and the item bytes (FMT-1).
- `BlockWriter` (`push`, `push_with` to encode an item in place, `finish`), `Block::read` / `Block::records` reading in place, `block_len` (FMT-1).
- Describe records on track 0 (`Describe`: `Producer`, `Bundle`, `TrackDef`); `api_root_id` and `track_key` as in logring (FMT-1).
- A `TrackDef` has a stable key, API, bundle hash, resource path, label and `sticky` (FMT-1).
- `FileBlocks::next_good` skips bad blocks, handing each to a callback; `BlockBuf` is an owned checked block (FMT-1).
- `Describe` is evolvable: a variant a reader doesn't know reads as `Describe::Unknown` (FMT-1).
- `TapeWriter` (`create`, `append`, `write_block`, `tick`, `sync`, `finish`) writes blocks into a file with database-style durability (FMT-1).
- A new file is `NAME.partial`, renamed at `finish`. File and directory are synced after create and rename (FMT-1).
- A `SyncPolicy` syncs data: `None`, `EveryBlocks(n)`, `Interval(t)`, default 1 s. `File::sync_data` is `fdatasync`, `F_FULLFSYNC` or `FlushFileBuffers` (FMT-1).
- A failed write or sync is fatal for the file: `WriteError::Failed` afterwards, never retried (FMT-1).
- `Recovery::Resync` (`FileBlocks::with_recovery`) skips damage to the next magic, also past a damaged length (FMT-1).
- Tests cut a capture at every byte and flip every byte; fuzz target `tape-reader` (FMT-1).
- The book builds as a site of its own (`just book`, `just book-check`), apart from the WireWeaver book (BOOK-1).
- The book is published at https://tape.vhrd.tech/ from main by the `Book` workflow, after CI passes (BOOK-1).
- `TapeReader::read_chunk_head` and `series_timeline`: a track's grids from chunk heads, 335 bytes per 1 MiB chunk (FMT-10).
- `TapeSink`, `Tapes`, `MemSink`, `MemTapes`, `ww_tape_fs`'s `FileSink` and `Files`: writers write to files or memory, read while written (WRITE-2, FS-1).
- `SummaryHead::read` checks a summary block and gives its head and body, even for readers decoding no node (REPO-1).
- `FileSource::metadata` gives the open file's metadata, telling apart a piece replaced on disk (REPO-1).
- The writer, chain and resume build with alloc, without std; there a writer needs `set_session` or a piece head (REPO-1).
- Logo: mark, wordmark, lockups, icons and social card in `assets/logo`, exported by `just logo` from one Typst source (BOOK-1).
- `PieceTapes::One`: a chain's pieces back to back in one file or memory tape, cut in place (`cut_in_place`) (WRITE-6).
- `PieceChain::resume_on` of a one-file chain resumes its unfinished last piece or starts a new session's piece behind it (WRITE-6).
- A chain's `MemSink` reserves `CUT_SLACK`: worst reader wait 0.6 ms to 0.16 ms (WRITE-5).
- `write_chunk` skips reading its chunk back; caller blocks are CRC-checked once: 1 MiB chunk 857 µs to 466 µs (WRITE-4).
- Book pages for newcomers: tape concepts, writing and resume, pieces and files, reading, numbers, and tapes against logring (BOOK-1).
- Book figures: `ww_tape_figures` draws 4 from blocks ww_tape writes (`just book-figures`, checked by a test); 6 drawn by hand (BOOK-1).
- Tests check the book against the crate: format.md's layouts, offsets, kinds and caps, and run the pages' example (BOOK-1).
- `FromFile<T>`: a count, length or offset read from file, used only through a named cap or known length (READ-2).
- Reserved, refused until built: codecs `SERIES` (49) and `RUNS` (36), `Element::LEAVES` (13) (FMT-7).
- Reserved, refused until built: `ColumnKind::PAYLOAD_LEAF` (7), summary head bytes 54..56 (FMT-7).
- `Codec::OUTER`, `is_outer`, `inner`: bit 7 of a codec byte marks an outer-coded column, refused until a codec exists (FMT-7).
- `FileBlocks` keeps to one session: another session's stale blocks end the data; gaps within `Layout::gap_max` are read past (FMT-7).
- `SessionTag` (random, seeded, or of a piece id), `Block::session`, `TapeWriter::next_id`, `session`, `set_session`; chains derive their session (FMT-7).
- Index, finish, tail, piece head and describe repeat blocks carry the last counted seq, outside seq order (FMT-4).
- `times`: event time codec: implicit or linear reference per 128 starts, three end modes, packed flags with group OR (CODEC-2).
- Chunk blocks (`BlockKind::Events`, `Series`): a self-locating `ChunkHead` and typed columns with codec ids, read in place (FMT-3).
- A CRC-32C per 64 KiB payload segment; `salvage` and `Recovery::Resync` mark bad segments of damaged chunks (FMT-3).
- `TypeRef` and `TypedItem` (and their owned forms) derive `Eq` and `Hash` (FMT-2).
- A block is a 32-byte header (magic, version, kind, length, record count, seq, time base), records and a CRC-32C (FMT-1).
- Blocks have variable length and are never padded (FMT-1).
- `FileBlocks` (std) reads back-to-back blocks from file or stream; skips bad blocks and reports a cut last one (FMT-1).
- Header and CRC trailer never change, so later-version blocks are checked and given out without records (FMT-1).
- An unknown block kind (`BlockKind::Other`) is given out with `Block::body_known` false, not taken for damage (FMT-1).
- `FileBlocks` reads the longest valid prefix by default (`Recovery::Prefix`) and reports `FileError::Cut`; trailing zeros are the end (FMT-1).
- A prefix stops at bad magic, length or CRC, a cut block or a data seq going back (FMT-1).
- Blocks are at most `MAX_BLOCK_LEN` (64 MiB); buffers grow with bytes read, never a stated length (FMT-1).
- `TapeWriter::record_removed` names pieces removed on purpose in the last piece's close, appended after it (WRITE-8).
- `check_chain` links over named removed pieces (`ChainLink::Removed`), checked by their ids and close hashes (WRITE-8).
- A head cut that removed-piece rows cover from seq 0 reads as `ChainReport::head_removed`, not head cut (WRITE-8).
- `ww_tape_example`: the drive motor controller's hour, recorded at any scale, crashed at any byte and resumed (BOOK-3).
- Book: the crash figures draw the drive's recording, and page doctests can call `ww_tape_example` (BOOK-3).
- A track's `items` say what they are: a WireWeaver stream, a ShrinkWrap type, bytes, numbers or a foreign format (FMT-12).
- `Describe::Schema` carries a foreign format's schema on track 0, put before its track and carried on a cut (FMT-12).
- `ElementDesc` describes a number by bits, exponent bits, sign, byte order, parts and zero (FMT-12).
- Series of described elements: any width packed LSB or MSB first, and f16, bfloat16 or fp8 stored exactly (FMT-12).
- A summary head names a described element by code 13 and its description in bytes 28..32 (FMT-12).
- Summaries of an element with a zero `p/q` hold `q·v - p` exactly; `SeriesSummaries::push_from` takes stored samples (FMT-12).
- An integer element narrower than its scalar clips at its own ends in summaries by default (FMT-12).
- Codecs 16 to 22 stay readable as fixed `RAW` layouts; no writer here chose them, so nothing is lost (FMT-12).
- The book's tracks chapter explains each kind of items, with an 8-bit IQ track as an example (FMT-12).

### Fixes

- CI's and the book's `cargo install` of `spl` no longer denies spl's own build warnings (REPO-84).
- `ww_tape_example`: the drive trips at 31 A and commands that limit, so its overcurrent fits 16-bit mA (BOOK-3).
- Book: a differing track hash no longer claims different data; the same items in other chunks hash differently (BOOK-2).
- A close syncs after its final index, before the close record, so a whole close never names unsynced blocks (WRITE-7).
- A tail counts only right after its close; one naming an older close no longer hides later bytes (WRITE-7).
- Sample, time and payload column errors name the column as text; the codec error is their `source()` (REPO-1).
- `ww_tape` builds without `alloc` again: the block, chunk and codec readers; a salvage there checks a starts column whole (READ-1).
- A file sink refuses a FIFO, socket or directory at once (`FsError::NotAFile`); a FIFO hung the open (REPO-1).
- A file name leaving no room for `.lock` is locked under its BLAKE3 hash as `HASH.lock` beside it (REPO-1).
- `WriteError`, `CutError` and `FsError` texts no longer repeat the error their `source()` returns (REPO-1).
- Block, chunk, summary and index errors print as text: a writer or reader error shows no Debug output (REPO-1).
- `ww_tape_fs`'s `writer::resume` and `chain::resume` with nothing to resume give `FsError::NoPiece` naming the file or directory (REPO-1).
- `MemError<K>`, `MemSink<K>` and `MemTape<K>` take the store's key type; `Exists`, `Locked` and `Unfinished` carry the key (REPO-1).
- `MemError::Base` says why a piece start was refused (`BaseRefused`), in its text (REPO-1).
- `WriteError` and `CutError` texts include the error they wrap: `creating a writer: x.wwt: locked by another writer` (REPO-1).
- A chain resume reads each track's last chunk only in the newest piece holding one, not in every piece (FMT-11).
- A salvaged starts column decides each group once on read; `get` and `is_suspect` decode no group per item (CODEC-2).
- `verify` takes every damaged block listed inside bytes no block explains, and runs linear in blocks and entries (READ-3).
- `RangeHash::headless` counts the pieces folded whose head doesn't read: what the hash covers there no head vouched for (WRITE-6).
- A final index out of track and offset order is refused by every read, `entries` too, not sorted first (READ-4).
- `Recovery::Resync` reports a block met again with other bytes (`FileError::Replaced`), as `Recovery::Prefix` does (WRITE-6).
- `FileBlocks` refuses a piece head of another integrity level (`BlockError::UnhandledIntegrity`); it read the piece as its own (WRITE-6).
- A refused finish block is kept as `PieceInfo::finish_error`; the piece's tail then ends no chain, which is open (WRITE-6).
- A deferred chunk of a track with an owner counts for its monotone relations; a later decrease passed (FMT-11).
- Starts and monotone relation values that decrease inside a group are refused on read, suspect in salvage (CODEC-2, FMT-11).
- A damaged chunk a resume keeps goes into its track hash by its entry's unit hash, not left out (WRITE-6).
- A deferred block goes before any later block of its track; `write_block` after deferred blocks no longer replaces one (WRITE-6).
- A chunk's range comes from its own relation column: kept by a resume, `write_block` and `adopt_block` (FMT-11).
- `Recovery::Resync` reads up to `RESYNC_AHEAD_MAX` (128 MiB) ahead to find where `Recovery::Prefix` goes on past a stretch (FMT-7).
- `PieceChain` resume refuses a last piece whose head is damaged; it resumed headless and its next cut failed (WRITE-6).
- The content hash's walk reads a bounded multiple of a piece (`WALK_MISS_PER_BYTE_MAX`); crafted headers made it quadratic (WRITE-6).
- `FileBlocks` steps over a chunk marked `FLAG_PAYLOAD_UNCHECKED` as `FileError::Refused`; Prefix cut there, Resync took it for damage (WRITE-6).
- Index entries are checked alike on every read: unhashed or unknown flags, a decreasing or non-chunk range refused (FMT-11, WRITE-6).
- `track_entries` refuses a final index naming a block twice or overlapping blocks; `range_hash` folded such a chunk per entry (WRITE-6).
- `TapeReader::chain`'s indices are into `pieces()`; they counted only the pieces with a head (WRITE-6).
- Relation columns are checked against the track on read (`TimesError::Relation`) and salvaged as times are (FMT-11).
- State lookups keep a piece's entries sorted once (`STATE_CACHE_MAX`) and spend decoded and kept bytes from `STATE_READ_MAX` (FMT-9).
- `Lookup` and `DefinitionsAt` gain `uncovered`: stretches before the place the index doesn't cover (FMT-9).
- A piece of another format version is reported where met (`PieceInfo::version`), not refusing or skipping the tape (FMT-9).
- A full state-entry cap no longer stops a cut or a finish: deferred blocks are placed with no puts (FMT-9).
- `write_chunk` makes and checks a chunk before putting its definitions; a refused chunk writes nothing (FMT-9).
- `put_block` gives each relayed record what it needs, batched into few blocks (FMT-9).
- State lookups charge a coded body's decoded length before decoding; a spent budget sets `spent`, not `lost` (FMT-9).
- `OpenOptions::state_read_max` sets a state lookup's read budget (FMT-9).
- A reader keeps sorted state entries in one cache over all pieces, least recently used out (`OpenOptions::state_cache_max`) (FMT-9).
- On a raw medium, stale data of another version ends the data instead of starting a piece (FMT-9).
- `TapeWriter::finish` returns `WriteError::Index` instead of panicking when the finish padding misses 4 KiB (FMT-8).
- `TapeReader::open` finds finished pieces by their tails when an unfinished piece without a checkpoint follows them (FMT-8).
- An index block of no entries reads back; the reader refused the entry length as longer than the block (READ-2).
- `Element::Unknown` codes past 255 no longer truncate to a known element's code (READ-2).
- A delta column of 4 GiB or more is refused instead of panicking the encoder (READ-2).
- A uvar whose 10th byte holds more than bit 63 is refused, not truncated (READ-2).
- Item numbers near `u64::MAX` no longer wrap in summary nodes, event trees and walk probes (READ-2).
- `EventTimes::is_suspect` and the column `is_suspect*` are false past the last item instead of panicking (READ-2).
- Index blocks with a zero-length, oversized or overflowing entry are refused on read and on write (READ-2).
- `bitpack::Width::read` and `packed_len` saturate instead of overflowing on huge indices and counts (READ-2).
- Merging series stats with huge clipped counts saturates; `SeriesTimeline::from_records` is no longer quadratic (READ-2).
- `TapeReader` reads the stretch after a checkpoint with the piece's gap rules, as `FileBlocks` does (FMT-7).
- `TapeWriter` copies only a whole describe set, never part of one still being written (FMT-7).
- A replaced block leaves the index as it leaves a walk, in `TapeWriter`'s index and in scans (FMT-7).
- Gap probing is bounded: `Layout::is_valid`, `GAP_MAX_MAX`, `GAP_PROBES_MAX`, `GAP_CHECKS_MAX`; probes read header by header (FMT-7).
- A duplicate of the last block after a gap resumes the data instead of cutting it (FMT-7).
- **Breaking:** a scale that doesn't encode is `ChunkError::Scale`, not `Invalid`, its cause kept (FMT-3).
- A file sink locks `NAME.lock` per process (record lock): a forked child no longer makes resumes fail `Locked` (REPO-1).
- A file sink's lock covers the file under any name: links, `NAME.partial`, hard links within a process (REPO-1).
- A file sink never follows a link at `NAME.lock`; a non-regular file there is `FsError::NotAFile` (REPO-1).
- On Windows `NAME.lock` stays after the writer ends; it holds no lock and the next writer takes it (REPO-1).
- `FsError` texts name the file, the action and the kind once, as in `x.wwt: locked by another writer` (REPO-1).
- A resume replays kept bytes along verify's walk: good blocks in junk are taken, listed damaged ones kept (WRITE-6).
- `TapeReader::verify` replays the piece: each final-index entry must match its writer's entry for the block at its offset (READ-3).
- `TapeReader::verify` checks that each finish row is the fold of its track's blocks (READ-3).
- `range_hash` counts an entry of a kind it doesn't fold in `skipped` (READ-3).
- `range_hash` checks a read chunk's range against its columns; fuzz target `tape-index` holds its oracle (READ-3).
- `range_hash` treats chunks restating the previous chunk's items as copies only if unit hashes match; else `ReadError::Overlap` (WRITE-6).
- Chunks read by index entry must match its kind, track id and number, first item and count (READ-3).
- `range_hash` on an unhashed entry and `read_chunk_head` refuse another chunk (`IndexError::BadEntries`) (READ-3).
- Chain resumes keep every monotone relation's newest value from each track's last chunk, not only the range one (FMT-11).
- `Recovery::Resync` reads every block `Recovery::Prefix` reads: a session met in a gap no longer hides later blocks (FMT-7).
- `range_hash` without an index errs on a damaged chunk, counts unexplained bytes (`RangeHash::skipped`), folds copies once (WRITE-6).
- Lookups, the chain check and resumes refuse a piece head of another integrity level with a typed error (WRITE-6).
- A piece with a damaged head stays in the chain (`HeadStatus::Lost`, `ChainLink::HeadLost`), not a gap (WRITE-6).
- A piece number past the last, an over-long `Read` or an offset past u64 errs, not panics (READ-2).
- On a raw medium, blank space longer than the gap ends the walk; the rest is not read (FMT-7).
- The format text says what describe copies (repeats, backup, next piece) hold: sticky state as of their run (FMT-4).
