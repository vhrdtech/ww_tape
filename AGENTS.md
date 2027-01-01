# AGENTS.md

Guidance for AI code assistants working in this repository.

## What this is

ww_tape is the tape format of [WireWeaver](https://github.com/vhrdtech/wire_weaver): tracks of typed records in
self-checking, variable-length blocks, for live feeds, log files and raw media. It is layer 3 (storage) of WireWeaver.

It takes [shrink_wrap](https://github.com/romixlab/shrink_wrap) and [exact_units](https://github.com/romixlab/exact_units)
by git, and `ww_version` from [ww_base](https://github.com/vhrdtech/ww_base). Of the framework it needs only one
dev-dependency, `wire_weaver_evolution`, for the API snapshot check. WireWeaver (the link tap, the client's recorder,
`ww explain`) and applications take it by git.

Read the pages in the order of the nav in `zensical.toml`; `docs/format.md` is the reference, block by block. The
exact byte layouts are in the module docs (`ww_tape/src/lib.rs`, each `mod.rs`), authoritative where docs are unclear.

The docs are the ww_tape book, a Zensical site of its own: `zensical.toml` configures it and `just book-check` builds
it. It links the WireWeaver book (`https://ww.vhrd.tech/...`) and the logring book by URL and includes neither.

WireWeaver's book links here by URL too, so keep the headings other books link to. `docs/writers.md` says how a
chapter reads and how it marks terms, links code and includes tested code.

## Layout

| Path | What |
| --- | --- |
| `ww_tape/` | blocks, definitions on track 0, state tracks and their lookups, chunks and their time, sample and payload columns, summary heads, index, close and tail, pieces, `TapeWriter`, `FileBlocks`, `TapeReader`; `golden/` the golden files |
| `ww_tape_codecs/` | column codecs with no notion of a block, over slices, ids and scalars: `bitpack`, `crc32c`, `flag_runs`, `from_file`, varints, `lz4`, `samples`, `times`, `lengths`, the summary kernels; `ww_tape` re-exports them |
| `ww_tape_summary/` | summary nodes above the core: `EventTree`, `SeriesSummaries`, `Summary` read in place, `EventNode`, `ChannelStats`, scales; re-exports the head types; `golden/` its golden file |
| `ww_tape_mux/` | `TapeMux`: a chain written from its own thread; handles (`EventsHandle`, `GridHandle`, `ChunkSender`, `RecordsHandle`, `RelayHandle`, `StateHandle`) send through a byte-bounded queue; `ProgressWatch` for readers in its process |
| `ww_tape_fs/` | everything that names a path: `FileSink`, `FilePieces`, `FileSource`, the lock on the open file and its fork handler, `writer::{create, append, resume, cut}`, `chain::{create, resume}`, `mux::{create, resume}`, `follow` (`ChainFollower`, `TrackFollower`, `TimeMerge`), `mapped` (`MappedTape`: items as slices of a mapped file) |
| `ww_tape_remote/` | tapes of another machine: `Transport` (the application's), `RemoteFolder`, `RemoteFile` (a `ByteSource`, `Reading::{Wait, Present}`), `RemoteChain` (followed), `BlockCache` (blocks on disk with their hashes, under a limit) |
| `ww_tape_tests/`, `ww_tape_testalloc/`, `ww_tape_golden/` | the integration tests (`tests/it`), through the public API; the book pages against the code and the code they include (`tests/it/book_pages.rs`); `Counting`, the global allocator that counts the heap for heap tests, the memory bench and fuzz cases; `check`, a test's bytes against its golden file and the guard on their update |
| `ww_tape_book_outputs/` | `check`: a program's output the book shows, in `docs/generated/`; a stale file fails its test, `just book-outputs` writes it |
| `ww_tape_fuzz/` | the fuzz target bodies (`targets`), hostile block builders (`hostile`), `seeds/` and their replay as tests, `ww_tape_fuzz_seeds` |
| `ww_tape_bench/` | what every bench binary shares: `--json`, `--color`, `--version`, completion, the timing loop, the run's report |
| `ww_tape_bench_report/` | a bench report as its JSON holds it: commit, build, host and machine, tables with their load; serde only |
| `ww_tape_codecs_benchmarks/` | float sample codecs on simulated, decoded and sensor data |
| `ww_tape_benchmarks/` | one binary per bench: `summaries`, `tracks`, `chunks`, `drive`, `event_times`, `starts`, `relations`, `mem_reader`, `carried`, `keys_tick`, `memory`, `rf_core`, `rf_chain`, `handles`, `read_check`, `follow`, `index_rows`, `levels` (README lists what each measures) |
| `examples/example_drive/` | the book's running example: the drive motor controller's hour at any scale, a crash at any byte, the resume; `cargo run -p example_drive` prints the story's numbers |
| `examples/example_capture/` | what the cases share: the memory window and its triage (`window`), the RF signal (`rf`), deterministic chain options |
| `examples/example_settings/` | the settings case: a controller's parameters on a keyed state track, a group of puts, a firmware image on a bytes track |
| `examples/example_rf/`, `examples/example_ethernet/`, `examples/example_wideband/` | the cases: the RF capture into a piece or two chains; a 10 Gbps link over receive queues and muxes; a 1 GS/s receiver in channels; `ram` of the last two into the memory window, keeping the pieces around each TCP reset or burst |
| `ww_tape_figures/` | the book's figures that show bytes or numbers, drawn from blocks ww_tape writes into `docs/plots/` (`just book-figures`; a test checks them) |
| `fuzz/` | cargo-fuzz targets (`tape-*`), a workspace of its own on nightly; each target calls `ww_tape_fuzz` |
| `docs/` | the pages of the format; `figures/` drawings by hand, `plots/` drawn by `ww_tape_figures`, `shots/` eventfull screenshots of recorded data (`just book-shots` copies them from an eventfull checkout) |

What builds on ww_tape stays in WireWeaver: `ww_tape_bundle` (track name paths from an API bundle, above `ww_self`),
`ww_tap` (the link recorder), `tests/tape_identity`, the client's tap decoder.

## FEATURES.md

`FEATURES.md` is the feature tracker and roadmap, the only place status is kept. Check it before starting a feature
and update the matching item in the same change when finishing one (conventions at its top).

- IDs carry their area's prefix (`FMT`, `TRACK`, `WRITE`, `MUX`, `READ`, `FS`, `CODEC`, `SUM`, `BOOK`, `EX`,
  `REPO`) and are stable: never renumber or reuse one. A new item takes the next free number of its area.
- Use IDs in commits, CHANGELOG entries and `// TODO(FMT-1): ...`.
- When talking to the user, name an ID with a 2-4 word kebab-case slug from its title: `FMT-4 index-close-tail`.

## Commands

```sh
just test --changed   # the crates changed against main and their dependents; before a session's work is ready
just test             # everything: nextest, doctests, just check, a smoke run of every fuzz target
just lint             # fmt, cargo sort -w -g, typos, clippy, rustdoc -D warnings, just api-check, spl check
just check            # the reader, writer, chain and codecs for wasm32 without std (READ-1)
just coverage         # nextest under cargo-llvm-cov: lcov and ww_tape_coverage's table per crate in target/coverage/
just api-check        # ww_tape's version and wire line against ww_tape/api_snapshots/; skipped without `ww`
just fuzz-tape-<target>   # one fuzz target until stopped, with its libFuzzer limits
just tape-golden-update   # rewrite golden/*.hex after a deliberate format change
just bench-<name>         # one bench at release, `--json FILE` for its report (ww_tape_benchmarks/README.md lists them)
just bench-book           # every bench the book draws from into docs/bench/ARCH/; `just book-figures` draws them
just book-check           # the book (docs/) with warnings as errors, then spl's prose lints (deny)
just book-outputs         # write docs/generated/ again: the outputs the book shows, from the tests named book_output
just book-refs            # vz prep: checks docs/glossary.toml, indexes the code links; every book build runs it
```

- Single test: `cargo nextest run -p ww_tape <test>` (`-p ww_tape_tests` for an integration test).
- Plain `cargo sort` flattens grouped tables: always pass `-w -g`. Project words go into `typos.toml`.
- CI (`.github/workflows/ci.yml`) fails on any warning; its coverage job uploads to Codecov, the table in the job summary.
- `ww_tape`, `ww_tape_codecs`, `ww_tape_summary`, `ww_tape_mux`, `ww_tape_fuzz` and `ww_tape_tests` build at opt-level
  3 in tests: the hostile streams decode a million blocks, the mux tests resume at every block boundary.

## The format is a contract

- Golden files (`golden/v{VERSION}*.hex` of `ww_tape` and `ww_tape_summary`) and a determinism test pin the bytes of
  every block kind. The same input gives the same bytes.
- A change of what a reader accepts is a format change: raise `VERSION`, a breaking CHANGELOG entry, new goldens by
  `just tape-golden-update` (it keeps released ones). Where copies lie and how large blocks are is the writer's choice.
- A compatible change raises `WIRE`'s revision instead (`v2-w2.1-*.hex`). Older goldens stay: tests read or refuse them.
- Readers take damaged or hostile bytes. A number read from a block is a `FromFile<T>` (READ-2).
- Such a number reaches a length, an allocation or a loop only through a named cap or a length already known. The
  caps are `pub const`s listed in the crate docs' table of caps.
- The workspace `[lints]` deny panics, unchecked arithmetic, indexing and casts. An exception is an
  `#[expect(.., reason = "..")]` naming its invariant.
- Every decoder has a fuzz target and a hostile target. A fixed input goes into `ww_tape_fuzz/src/seeds.rs`
  (`FIXED_INPUTS`, or a `fix-<commit>-<what>` seed builder) and `cargo run -p ww_tape_fuzz --bin ww_tape_fuzz_seeds
  -- write` regenerates `seeds/`; a known, unfixed failure goes into `KNOWN_INPUTS` and `tests/it/known.rs`.
- Claims about bytes, sizes or speeds in docs are never hand-derived: run the code or the bench and copy the output.

## Speed and vector kernels

`bitpack` and the summary kernels (`ww_tape_codecs`) have AVX-512, AVX2 and NEON paths picked at run time. Tests and
fuzz targets check each one against the scalar path.

Measure a change to a hot path with the benches before and after, at release. The numbers go into the commit body
or the docs page they change.

## Proper fixes, never a lost capability

- A bug or limit found on the way is fixed where it lives, as its own commit, with a test that fails without it.
- A removal, replacement or refactor keeps everything that worked before. Never narrow tests, docs or
  `FEATURES.md` to fit a loss.
- Flaky and slow tests: find the cause, never raise a limit (`.config/nextest.toml` holds hang detectors only).

## Dependencies

- Git dependencies have no `rev` or `tag`: `Cargo.lock` pins the commit, `cargo update -p NAME` moves it.
- To develop alongside a dependency, put a `[patch."https://github.com/..."]` into an uncommitted
  `.cargo/config.toml` in a parent directory. Never put it into `Cargo.toml`, and commit no `Cargo.lock` that names
  a patched path.
- WireWeaver must follow some changes: an API it calls, a format change. Check such a change there before it lands,
  with a `[patch."https://github.com/vhrdtech/ww_tape"]` and its tap tests.
- `ww_tape/api_snapshots/` holds a snapshot per release, written by `ww api save ww_tape` after the version bump.
  `tests/evolution.rs` and `just api-check` check the source against the newest (`wire_weaver_evolution`, dev only).
- `Describe` and the types it names are saved data on wire line 1 (`[package.metadata.wire_weaver]`, TRACK-13): a
  compatible addition bumps the revision, a break starts a new line. A typed track or item takes only types of a crate
  on `w1.0` or later, per wire_weaver's AGENTS.md, "Calls and files differ"; the writer refuses others (TRACK-14).
- Dependencies live in the root `[workspace.dependencies]`. Crates inherit `authors`, `edition`, `rust-version`,
  `license`, `repository` and `[lints]`.
- The workspace `[lints]` hold the panic-class lints. Tests, benches, the figures and the fuzz bodies allow those
  that fire at their crate root, with a reason.
- No C build step: `lz4_flex` is pure Rust and pinned exactly, since payload columns must compress to the same bytes.
- `no-sys-crates` allows `cc` (`blake3` built `pure` compiles no C) and, for their `links` key alone, `rayon-core` and
  `wasm-bindgen-shared` (a browser page's clock). rayon is a dependency of the example crates only.

## Changelogs, commits and versions

- Every user-visible change gets a line under `## [Unreleased]` in `CHANGELOG.md`, in the same change, with the item
  id. A breaking entry says what users must change.
- One section per kind (`### Breaking`, `### Features`, `### Fixes`), no blank lines inside a list.
- Commits use Conventional Commits with a scope (`feat(index): ...`) and a short imperative subject. The body has at
  most 5 lines on what and why. `Tested:` is a git trailer: in the last paragraph with `Co-Authored-By:`, after a
  blank line, never glued to the body. spl's `commit-tested-line` reads only trailers: run `spl check` before a push.
- A fix names its culprit: `Fixes: <12+ hex> ("subject")`. A move is never edited in the same commit.
- Work commits never bump versions; the release commit does. Each landing turns `## [Unreleased]` into a version
  section. Pre-1.0 a breaking change bumps the minor, anything else the patch.
- Public text (README, docs, CHANGELOG, commits, comments) is neutral: no private paths or internal tracker names.
