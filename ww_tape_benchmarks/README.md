# ww_tape_benchmarks

Benchmarks of `ww_tape`, one binary each. The float sample codecs are measured in `ww_tape_codecs_benchmarks`.

## The binaries

Every binary prints Markdown tables, each with the load average before and after it, and writes them as JSON with
`--json FILE`. `--help` lists a binary's settings. `just bench-book` runs the benches of the book's "Sizes and speeds"
into `docs/bench/`:

| Binary | Recipe | What |
|---|---|---|
| `drive` | `just bench-drive` | the book's running example at full scale: bytes by block kind, bytes per item, time to record |
| `event_times` | `just bench-event-times` | event start ticks against raw ticks, varints and Elias-Fano |
| `summaries` | `just bench-summaries` | series summaries, and the kernels against one statistic at a time |
| `chunks` | `just bench-chunks` | the writer's cost per series chunk, into a memory sink and a chain in one memory tape, and a track's timeline |
| `tracks` | `just bench-tracks` | tracks added one by one, puts and copies |
| `starts` | `just bench-starts` | a starts column read intact and salvaged |
| `relations` | `just bench-relations` | track relation columns |
| `mem_reader` | `just bench-mem-reader` | a reader's wait on a memory piece being written |
| `memory` | `just bench-memory` | the heap a writer holds over one piece, by tracks and block kind |
| `rf_core` | `just bench-rf-core` | the RF capture's writer and reader on one core, per codec |
| `rf_chain` | `just bench-rf-chain` | the RF capture into a chain of piece files at full speed, then read back |
| `carried` | `just bench-carried` | the definitions a piece carries for the tracks of its head, and the most a cut carries |
| `keys_tick` | `just bench-keys-tick` | every key of a keyed track as of a tick, over 1 and 20 pieces, cold and warm; the keys changed in a range; values read |
| `ethernet` | `just bench-ethernet` | a protocol analyser on both directions of a 10 Gbps link: receive queues a port, one mux or two, against the link; the link into a window in memory, the triage's speed and the bytes it keeps |
| `wideband` | `just bench-wideband` | a wideband receiver at 1 GS/s in channels over one or several muxes, against its rate; one channel's overview read from its summaries; 250 MS/s into a window in memory, the triage's speed and the bytes it keeps |
| `read_check` | `just bench-read-check` | `TapeReader::read_block` of chunks and records blocks in memory, payload CRCs checked and not |
| `follow` | `just bench-follow` | a `ChainFollower` over a large tape in one file and in piece files, every block from the first; ns per look that finds nothing new |
| `index_rows` | `just bench-index-rows` | a final index's fixed layouts: entries read unchecked and checked, page rows, directory lists read and looked up, stretch rows, the block written; ns per entry or row |
| `levels` | `just bench-levels` | `write_chunk` at each integrity level into a reserved memory tape, and `MemPieces::seal` of the lower levels |
| `handles` | `just bench-handles` | events and series handles on a `TapeMux` against one thread writing a chain directly, by tracks |
| `archive_parallel` | `just bench-archive-parallel` | `verify`, `range_hash` and `resume` over a chain's pieces: one piece at a time against pieces in parallel with rayon, and BLAKE3's own multithreaded hashing for comparison |

## Summaries and tracks

The `summaries` binary measures series summaries in MB/s of sample bytes per element type. It measures three paths:
the `RAW` codec alone, `SeriesSummaries::push` with every statistic, and both. It prints the CPU's vector extensions and the load average with them.

```sh
just bench-summaries
just bench-summaries --frames 1024 --mib 64
```

The `tracks` binary adds tracks one by one, as a recorder that learns of a new source does. For each track it:

1. holds the track in its `Definitions` (`Definitions::define`);
2. writes one records block on it, and the writer puts the definition before that block;
3. closes the piece and reads its definitions back.

It prints the time to add the first 1 000, 5 000 and all tracks.

Then it writes a piece of `--piece-mib` (256 by default) with every track defined. Records blocks of `--block-kib` (4)
go on the tracks in use in turn.

It prints the bytes the writer put and copied: with every track in use, and with 1 % in use. Last, it prints the bytes
a writer hashes and copies per block when nothing needs writing.

```sh
just bench-tracks
just bench-tracks --tracks 100000
```

## RF capture

The `rf_core` binary times the writer and the reader on the RF capture of `example_rf`, on one core. The
samples of each chunk are made before it and not timed. It prints, per codec, what the writer spends on a chunk: the
codec, `TapeWriter::write_chunk` and the summaries. Then it reads a capture in memory, every chunk checked and decoded.

The `rf_chain` binary records the capture at full speed into a chain of piece files, a piece a minute, until the chain
holds `--gib` GiB. Worker threads make and code the chunks, and one thread writes them. It then opens every piece and
reads one second, counting the bytes and reads.

```sh
just bench-rf-core
just bench-rf-chain --dir /data/rf --gib 100 --remove
```

## Ethernet and wideband

The `ethernet` binary records the protocol analyser of `example_ethernet` at full speed. It takes both
directions of a 10 Gbps link at its line rate, with a capture and a decoder thread per receive queue. A run per number
of queues and of muxes writes into a store that keeps no bytes. With `--dir`, the most queues also write chains of
piece files there. It prints the frames a second and the share of the link the run kept up with.

It then captures the link into a window in memory (`ethernet::ram`), in one chain and in a chain per port. A triage
thread per chain keeps the pieces around each TCP reset. It prints the capture's pace against the link's and the
seconds of the link half the machine's memory holds. It also prints the triage's speed and the bytes kept. With `--dir`, the most
chains and queues keep their pieces in piece files there.

```sh
just bench-ethernet --dir target/bench-ethernet
just bench-ethernet --ms 500 --queues 1,2,4,8 --muxes 1,2
```

The `wideband` binary records the receiver of `example_wideband` at full speed. It splits 1 GS/s of IQ into
channels, each a producer thread, over one or several muxes. Each thread pushes chunks made before the run, so the run
times the recorder and not the signal. A run per number of channels, muxes and codec writes into a store that keeps no
bytes. With `--dir`, the most channels and muxes also write chains of piece files there.

A reader then draws channel 0's overview from its summary nodes, counting the bytes it reads.

It then captures 250 million samples a second into a window in memory (`wideband::ram`). One run replays chunks made
before it, and one makes the signal as it goes for `--live-ms`, with its bursts. It prints the same columns as `ethernet`; with
`--dir`, the live run keeps its pieces in piece files there.

```sh
just bench-wideband --dir target/bench-wideband
just bench-wideband --ms 500 --channels 8,16 --muxes 1,2,4,8
```

## Verify, range-hash and resume in parallel

The `archive_parallel` binary writes three piece sets under `--dir`, each sized so its own operation does real
BLAKE3 work:

- a closed chain at `Integrity::Full`, for `verify`;
- a closed chain at `Integrity::CrcOnly`, for `range_hash`: its index entries carry no stated unit hash, so
  `range_hash` reads and hashes every chunk's payload;
- several single-piece chains left unclosed, for `resume`'s content-hash walk.

Each operation is timed one piece at a time, then with pieces in parallel over rayon's thread pool. A last table
hashes each piece set's raw bytes with BLAKE3 alone, single- and multithreaded (`update_rayon`), as a ceiling.
A piece's content hash chains and substitutes chunk payloads, so `update_rayon` can't replace it inside `verify`.
The piece sets are removed when the bench finishes.

```sh
just bench-archive-parallel
just bench-archive-parallel --dir /data/bench-archive --verify-gib 40 --range-gib 20
```
