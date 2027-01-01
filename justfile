# `just jobs=N <recipe>` caps build and test parallelism for that run; unset leaves CARGO_BUILD_JOBS and
# NEXTEST_TEST_THREADS as inherited, or at cargo's default (the CPU count)
jobs := ""
export CARGO_BUILD_JOBS := if jobs != "" { jobs } else { env_var_or_default('CARGO_BUILD_JOBS', num_cpus()) }
export NEXTEST_TEST_THREADS := if jobs != "" { jobs } else { env_var_or_default('NEXTEST_TEST_THREADS', 'num-cpus') }
# Cargo's own warnings (an unused workspace dependency, a manifest key) are errors, as in CI, whose
# setup-rust-toolchain sets CARGO_BUILD_WARNINGS=deny: a tree red in CI cannot pass lint, test or the gate
export CARGO_BUILD_WARNINGS := env_var_or_default('CARGO_BUILD_WARNINGS', 'deny')

# `bench-book`'s RF chain: the directory it records into and the GiB it grows to. The directory needs that much free
# disk and is removed after the read; the default sits under target/, on disk
rf_dir := "target/bench-rf"
rf_gib := "100"

# The WireWeaver command line that checks the API snapshot: `ww` from PATH, or the binary `WW` names
ww := env_var_or_default('WW', 'ww')

fuzz_targets := "reader resume reclose lost-end follow-faults stores seal chunk summary index times samples series grid grid-hostile payloads records-hostile chunk-hostile times-hostile payloads-hostile samples-hostile series-hostile summary-hostile index-hostile reader-hostile state-hostile flags flags-hostile runs runs-hostile keyed keyed-hostile levels levels-hostile bytes bytes-hostile"
# cargo-fuzz defaults its fuzz target to the triple its own binary was built for; a
# prebuilt cargo-fuzz release (taiki-e/install-action's cargo-binstall fallback uses
# one) is a static musl build, so that default becomes a musl target this host never
# installed. Passing the host's own triple keeps the fuzz build on it regardless.
fuzz_host_triple := `rustc -vV | sed -n 's/^host: //p'`

# List all available targets
# The pinned nightly of the fuzz and miri recipes; rust-toolchain.toml pins the stable one
nightly := "nightly-2026-11-19"
# The book kit: cards, glossary, abbreviations, lexers, the footer stamp and the `vz` command, with its tested
# Zensical pinned as an extra, so this one pin covers both
kit := "vhrd-zensical[zensical]==0.4.0"
# The prose lints book-check runs: at deny in spirit_level.toml
prose_lints := "--only prose-run-words --only page-reading-time --only heading-words --only code-wall --only code-block-language --only passive-voice --only reading-ease --only orphan-pages --only page-title --only abbreviation-first-use --only term-before-definition --only paragraph-sentences --only sentence-words --only emoji --only page-links --only nav-entries"

default:
    @just --list

# The tests. `just test`: all of them (test-all). `just test --changed`: only the crates changed against main and
# the crates that depend on them (through tpm when installed, otherwise the full suite)
test *flags:
    {{ if flags == "--changed" { "changedtests run" } else { just_executable() + " test-all " + flags } }}

# Every test: nextest (unit and golden tests, the seed replay of every fuzz target, the hostile streams), the
# doctests, the builds of `just check`, and a short run of every fuzz target
test-all: check
    cargo nextest run --workspace --no-fail-fast
    # nextest does not run doctests
    cargo test --workspace --doc -q
    just fuzz-smoke

# cargo check what tests don't build: the positional reader, the writer and the chain for the browser, without std
# (READ-1); the mux for a page, which has no threads (MUX-7); the block, chunk, summary node and codec readers without alloc, warnings as errors
check:
    cargo check -p ww_tape --no-default-features --features=alloc --target wasm32-unknown-unknown
    RUSTFLAGS="-D warnings" cargo check -p ww_tape --no-default-features --target wasm32-unknown-unknown
    RUSTFLAGS="-D warnings" cargo check -p ww_tape_summary --no-default-features --features=alloc --target wasm32-unknown-unknown
    RUSTFLAGS="-D warnings" cargo check -p ww_tape_summary --no-default-features --target wasm32-unknown-unknown
    cargo check -p ww_tape_codecs --no-default-features --target wasm32-unknown-unknown
    RUSTFLAGS="-D warnings" cargo check -p ww_tape_mux --target wasm32-unknown-unknown

# nextest (unit and golden tests, the seed replay of every fuzz target, the hostile streams) under cargo-llvm-cov, which
# needs the llvm-tools component. Doctests are not measured: cargo-llvm-cov runs them only on a nightly rustdoc.
# The codecs' loops count in registers (counter promotion, as clang does), not in memory shared by the threads.
# Line coverage of the tests: target/coverage/lcov.info, and the table per crate in target/coverage/summary.md
coverage:
    mkdir -p target/coverage
    RUSTFLAGS="-C llvm-args=-do-counter-promotion" NEXTEST_PROFILE=coverage cargo llvm-cov nextest --workspace --all-targets --lcov --output-path target/coverage/lcov.info
    cargo run -q -p ww_tape_coverage -- target/coverage/lcov.info > target/coverage/summary.md
    cat target/coverage/summary.md

# Format, manifests, spelling, clippy and rustdoc as CI runs them, warnings are errors; then `just api-check` and
# every lint of spirit_level.toml (`spl check`)
lint: fmt-check
    typos
    cargo clippy --workspace --all-targets -- -D warnings
    cargo clippy --workspace --all-targets --all-features -- -D warnings
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
    just api-check
    spl check --progress never

# The formatting of the workspace and the fuzz workspace, and the order of the manifests
fmt-check:
    cargo fmt --all --check
    cd fuzz && cargo +{{ nightly }} fmt --check
    cargo sort -w -g --check

# Save ww_tape's API snapshot of the current version, as a release needs
api-save:
    cd ww_tape && WW_API_SAVE=1 cargo test --test evolution

# The files of a new version, written by `perch release` after its bump: the API snapshot
release-files: api-save

# ww_tape's version and wire line against its newest snapshot (`ww api check`); skipped with a note without `ww`
api-check:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! command -v {{ ww }} >/dev/null 2>&1; then
        echo "skipped: ww api check, ww missing (install WireWeaver's ww, or set WW to its path)"
        exit 0
    fi
    {{ ww }} api check ww_tape

# Rewrite the golden files of ww_tape and ww_tape_summary (golden/v{VERSION}*.hex) after a deliberate format or wire change; a golden the latest v* tag holds is refused (TRACK-1, FMT-3, CODEC-2, SUM-1, TRACK-3)
tape-golden-update:
    WW_TAPE_GOLDEN=update cargo nextest run -p ww_tape -p ww_tape_summary -p ww_tape_tests golden

# Float sample codecs of ww_tape on motor_sim, decoded speech and ADC data (CODEC-4); fetches the public-domain
# speech file (Roosevelt's Pearl Harbor address, Wikimedia Commons) once and checks it; `just bench-sample-codecs --help`
bench-sample-codecs *args:
    mkdir -p target/bench-data
    test -f target/bench-data/Roosevelt_Pearl_Harbor.ogg || curl -fsSL -o target/bench-data/Roosevelt_Pearl_Harbor.ogg https://upload.wikimedia.org/wikipedia/commons/f/fd/Roosevelt_Pearl_Harbor.ogg
    echo "90239988a1fc36a44f6531207c918544980bfea0  target/bench-data/Roosevelt_Pearl_Harbor.ogg" | sha1sum -c --quiet
    cargo run -q --release -p ww_tape_codecs_benchmarks -- --speech target/bench-data/Roosevelt_Pearl_Harbor.ogg {{ args }}

# Series summaries of ww_tape (SUM-3): MB/s per element type through the RAW codec, the summaries and both;
# `just bench-summaries --help`
bench-summaries *args:
    cargo run -q --release -p ww_tape_benchmarks --bin summaries -- {{ args }}

# ww_tape tracks added one by one, then the bytes put and copied per 256 MiB piece (TRACK-3); `just bench-tracks --help`
bench-tracks *args:
    cargo run -q --release -p ww_tape_benchmarks --bin tracks -- {{ args }}

# ww_tape: every key of a keyed track as of a tick, over 1 and 20 pieces (TRACK-19); `just bench-keys-tick --help`
bench-keys-tick *args:
    cargo run -q --release -p ww_tape_benchmarks --bin keys_tick -- {{ args }}

# ww_tape: the definitions a piece carries for the tracks of its head, per piece (TRACK-5); `just bench-carried --help`
bench-carried *args:
    cargo run -q --release -p ww_tape_benchmarks --bin carried -- {{ args }}

# ww_tape series chunks: ns per 1 MiB chunk the writer spends, and its parts (WRITE-4); `just bench-chunks --help`
bench-chunks *args:
    cargo run -q --release -p ww_tape_benchmarks --bin chunks -- {{ args }}

# ww_tape: the heap a writer holds over one 256 MiB piece, by tracks and block kind (BOOK-2); `just bench-memory --help`
bench-memory *args:
    cargo run -q --release -p ww_tape_benchmarks --bin memory -- {{ args }}

# ww_tape event times against raw ticks, varints and Elias-Fano: bytes, coding, item j and first at or after a tick
# (CODEC-2); the system journal workload reads this machine's last 20 days of journal times, when journalctl has them
bench-event-times *args:
    mkdir -p target/bench-data
    -journalctl -q --no-pager -o short-unix --since -20d | cut -d" " -f1 > target/bench-data/journal.txt
    cargo run -q --release -p ww_tape_benchmarks --bin event_times -- --journal target/bench-data/journal.txt {{ args }}

# ww_tape events chunk starts column: open intact and salvaged, get and is_suspect per item (READ-2); `just bench-starts --help`
bench-starts *args:
    cargo run -q --release -p ww_tape_benchmarks --bin starts -- {{ args }}

# ww_tape track relations: column bytes, encode, read, lower bound and write_chunk; `just bench-relations --help`
bench-relations *args:
    cargo run -q --release -p ww_tape_benchmarks --bin relations -- {{ args }}

# The book's running example at full scale: the drive's hour by block kind, bytes per item and time to record
# (EX-1); `just bench-drive --help`
bench-drive *args:
    cargo run -q --release -p ww_tape_benchmarks --bin drive -- {{ args }}

# ww_tape: the RF capture's writer and reader on one core, per codec (BOOK-2); `just bench-rf-core --help`
bench-rf-core *args:
    cargo run -q --release -p ww_tape_benchmarks --bin rf_core -- {{ args }}

# ww_tape: the RF capture into a chain of piece files in `--dir` at full speed, then read back; `just bench-rf-chain --help`
bench-rf-chain *args:
    cargo run -q --release -p ww_tape_benchmarks --bin rf_chain -- {{ args }}

# ww_tape: a protocol analyser on both directions of a 10 Gbps link through one mux or a mux per port, at full speed,
# then into a window in memory that keeps the pieces around each reset (EX-2, EX-4); `just bench-ethernet --help`
bench-ethernet *args:
    cargo run -q --release -p ww_tape_benchmarks --bin ethernet -- {{ args }}

# ww_tape: a wideband receiver at 1 GS/s in channels over one or several muxes at full speed, then an overview read
# from its summaries (EX-2); `just bench-wideband --help`
bench-wideband *args:
    cargo run -q --release -p ww_tape_benchmarks --bin wideband -- {{ args }}

# Events and series handles on a TapeMux against one thread writing a chain directly, by 1, 4 and 16 tracks (MUX-2); `just bench-handles --help`
bench-handles *args:
    cargo run -q --release -p ww_tape_benchmarks --bin handles -- {{ args }}

# ns per block of TapeReader::read_block with payload CRCs checked and not, chunks and records blocks in memory (REPO-1); `just bench-read-check --help`
bench-read-check *args:
    cargo run -q --release -p ww_tape_benchmarks --bin read_check -- {{ args }}

# ww_tape's follower over a tape that is there, and a look that finds nothing new (READ-6); `just bench-follow --help`
bench-follow *args:
    cargo run -q --release -p ww_tape_benchmarks --bin follow -- {{ args }}

# ns per entry and per row of a final index's entries, page rows, directory lists and stretch rows, and per entry
# written (FMT-25); `just bench-index-rows --help`
bench-index-rows *args:
    cargo run -q --release -p ww_tape_benchmarks --bin index_rows -- {{ args }}

# ns per chunk written at each integrity level, and of a seal to Full, series and events chunks in memory (FMT-14); `just bench-levels --help`
bench-levels *args:
    cargo run -q --release -p ww_tape_benchmarks --bin levels -- {{ args }}

# Worst wait of a reader of a memory piece while it is written, with and without reserving it (WRITE-5); `just bench-mem-reader --help`
bench-mem-reader *args:
    cargo run -q --release -p ww_tape_benchmarks --bin mem_reader -- {{ args }}

# verify, range_hash and resume over a chain's pieces: one piece at a time against pieces in parallel with rayon,
# and BLAKE3's own multithreaded hashing for comparison (FS-2); writes tens of GB under `--dir` (default target/,
# removed after); `just bench-archive-parallel --help`
bench-archive-parallel *args:
    cargo run -q --release -p ww_tape_benchmarks --bin archive_parallel -- {{ args }}

# Every bench the book draws from ("Sizes and speeds", "The definitions a new piece carries", "Writing from many
# threads", "When bytes go bad", "Checking many pieces at once", "Keeping what matters of a 10 Gbps link", "Keeping the bursts of a fast band"), at
# release, into `dir`: the running machine's directory, docs/bench/x86_64 or docs/bench/aarch64 by its architecture
# (`just bench-book docs/bench/NAME` names another). The book draws its charts and tables from every directory of
# docs/bench, a machine each (`just book-figures`). `just jobs=N bench-book` caps the build's jobs. Each bench runs on
# one core, except rf_chain (8 workers and a writer thread), handles (up to 16 producer threads and a writing thread), ethernet (up to 16 producer threads and two muxes) and
# wideband (up to 16 channel threads and 4 muxes). ethernet writes about 5 GB into target/bench-ethernet and wideband
# about 3 GB into target/bench-wideband; each removes its chains. archive_parallel writes about 21 GB into
# target/bench-archive-parallel and removes it; it wants a quiet machine.
# rf_chain needs `rf_gib` GiB free on the disk of `rf_dir` (100 GiB by default), and removes its chain after the read:
# `just rf_dir=/data/rf bench-book` puts it elsewhere.
# A report names the commit it ran, so the tree must be clean, and every bench is built before the first report is written
bench-book dir=("docs/bench/" + arch()):
    test -z "$(git status --porcelain)" || (echo "bench-book: commit or drop the changes first, a report names its commit" && exit 1)
    cargo build -q --release -p ww_tape_benchmarks -p ww_tape_codecs_benchmarks
    mkdir -p {{ dir }}
    just bench-sample-codecs --json {{ dir }}/sample_codecs.json
    just bench-event-times --json {{ dir }}/event_times.json
    just bench-summaries --json {{ dir }}/summaries.json
    just bench-chunks --json {{ dir }}/chunks.json
    just bench-tracks --json {{ dir }}/tracks.json
    just bench-drive --json {{ dir }}/drive.json
    just bench-carried --json {{ dir }}/carried.json
    just bench-memory --json {{ dir }}/memory.json
    just bench-rf-core --json {{ dir }}/rf_core.json
    just bench-rf-chain --dir {{ rf_dir }} --gib {{ rf_gib }} --remove --json {{ dir }}/rf_chain.json
    just bench-handles --json {{ dir }}/handles.json
    just bench-read-check --json {{ dir }}/read_check.json
    just bench-levels --json {{ dir }}/levels.json
    just bench-ethernet --dir target/bench-ethernet --json {{ dir }}/ethernet.json
    just bench-wideband --dir target/bench-wideband --json {{ dir }}/wideband.json
    just bench-archive-parallel --json {{ dir }}/archive_parallel.json

# Build the book (docs/, zensical.toml) into site/ with Zensical
[group('book')]
book: book-refs
    uv run --with "{{ kit }}" zensical build --clean

# Serve the book at http://localhost:8000 and rebuild it on every change
[group('book')]
book-serve: book-refs
    uv run --with "{{ kit }}" zensical serve

# The book's checks: the frame, the strict build, then the prose lints, so a step down a level, a broken link or a
# long page cannot land
[group('book')]
book-check: book-frame book-strict book-prose

# The book's frame (book_checks.toml): the nav in level order, a level on every page, no page twice, no bare `rust`
# fence beyond the waived ones, no generated file that no page includes; ww_tape_tests runs it in `just test` too
[group('book')]
book-frame:
    uv run --with "{{ kit }}" vz check

# Build the book with warnings as errors: a link to a missing page, anchor or figure fails; links to other sites are not fetched
[group('book')]
book-strict: book-refs
    uv run --with "{{ kit }}" zensical build --clean --strict

# Write the program outputs the book shows (docs/generated/) again: every test named `book_output*`, through
# ww_tape_book_outputs; a stale file fails `just test`
[group('book')]
book-outputs:
    WW_TAPE_BOOK_OUTPUTS=write cargo nextest run --workspace -E 'test(/book_output/)'

# Check the glossary (docs/glossary.toml) and write what the book's references read: the index of the crates' public
# items (target/vz/code_index.json), the cards' stylesheet and script, what is proofread (target/vz/review.json),
# and the footer's build stamp and its age script (not in git)
[group('book')]
book-refs:
    uv run --with "{{ kit }}" vz prep --name ww_tape
    # what is proofread, for the read badge and review marks; without glossator the book shows none
    if command -v glossator >/dev/null; then mkdir -p target/vz && glossator book export > target/vz/review.json; fi

# The book's prose lints of spirit_level.toml (sentence and paragraph length, reading time, terms). Without spl it fails
# in CI and is skipped elsewhere
[group('book')]
book-prose:
    #!/usr/bin/env bash
    set -euo pipefail
    if ! command -v spl >/dev/null 2>&1; then
        if [ -n "${CI:-}" ]; then
            echo "error: spl is missing in CI; install it as ci.yml does"
            exit 1
        fi
        echo "skipped: spl check of the book's prose, spl missing (install spirit_level's spl)"
        exit 0
    fi
    spl check --progress never {{ prose_lints }}

# Copy the data figures eventfull renders from example_drive's tapes into docs/shots, with the eventfull commit they
# came from; refuses when that checkout's shots differ from its commit. No eventfull build here
[group('book')]
book-shots eventfull="../eventfull":
    test -z "$(git -C {{ eventfull }} status --porcelain -- crates/eventfull_book_shots/shots)"
    cp {{ eventfull }}/crates/eventfull_book_shots/shots/*.png {{ eventfull }}/crates/eventfull_book_shots/shots/manifest.toml docs/shots/
    echo "eventfull = \"$(git -C {{ eventfull }} rev-parse HEAD)\"" >> docs/shots/manifest.toml

# Rewrite the figures of the book pages drawn from the format (docs/plots/*.svg, ww_tape_figures); a test fails until
# they match what it draws
book-figures:
    cargo run -q -p ww_tape_figures -- docs/plots

# Export the logo from assets/logo/logo.typ: SVG of each variant, PNG files at fixed sizes. Needs typst 0.13 or
# newer; the font (JetBrains Mono Bold, SIL OFL) is in assets/logo/fonts, system fonts are ignored
logo: logo-vector logo-png

logo-vector:
    just _logo ww_tape-light.svg lockup light
    just _logo ww_tape-dark.svg lockup dark
    just _logo mark-light.svg mark light
    just _logo mark-dark.svg mark dark
    just _logo wordmark-light.svg wordmark light
    just _logo wordmark-dark.svg wordmark dark
    just _logo icon.svg icon dark
    just _logo icon-small.svg icon-small dark
    just _logo ../../docs/assets/ww_tape_icon.svg icon-small dark

logo-png:
    just _logo png/ww_tape-light-640.png lockup light 640
    just _logo png/ww_tape-light-1280.png lockup light 1280
    just _logo png/ww_tape-dark-640.png lockup dark 640
    just _logo png/ww_tape-dark-1280.png lockup dark 1280
    just _logo png/mark-light-256.png mark light 256
    just _logo png/mark-light-512.png mark light 512
    just _logo png/mark-dark-256.png mark dark 256
    just _logo png/mark-dark-512.png mark dark 512
    just _logo png/icon-small-16.png icon-small dark 16
    just _logo png/icon-small-32.png icon-small dark 32
    just _logo png/icon-small-48.png icon-small dark 48
    just _logo png/icon-128.png icon dark 128
    just _logo png/icon-256.png icon dark 256
    just _logo png/icon-512.png icon dark 512
    just _logo png/social.png social dark

# One variant: the output's extension picks the format, size is the longer side in pixels (empty: natural size)
_logo out kind theme size="":
    typst compile --ppi 72 --font-path assets/logo/fonts --ignore-system-fonts --input kind={{ kind }} --input theme={{ theme }} --input size={{ size }} assets/logo/render.typ assets/logo/{{ out }}

# Install cargo-fuzz (fuzzing needs a nightly toolchain)
fuzz-install:
    cargo install cargo-fuzz

# Every fuzz target, built side by side, for 2000 runs: a smoke run, part of `just test` (the seed replay in
# ww_tape_fuzz runs every seed)
[working-directory('fuzz')]
fuzz-smoke:
    cargo +{{ nightly }} fuzz build -O --target {{ fuzz_host_triple }}
    for t in {{ fuzz_targets }}; do cargo +{{ nightly }} fuzz run -O --target {{ fuzz_host_triple }} tape-$t -- -runs=2000 -max_len=4096 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10 || exit 1; done

# The targets below run with libFuzzer limits: -rss_limit_mb=1024 (1 GiB of memory), -malloc_limit_mb=128 (no
# single allocation over 128 MiB) and -timeout=10 (10 s per input); an input over one is a crash. The corpus a run
# grows (fuzz/corpus) and a crash (fuzz/artifacts) stay out of git.
# Fuzz the ww_tape file reader: prefix and salvage walks over any bytes
[working-directory('fuzz')]
fuzz-tape-reader:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-reader -- -max_len=65536 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape's writer resuming a cut and mutated unclosed piece: it closes whole (WRITE-2)
[working-directory('fuzz')]
fuzz-tape-resume:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-resume -- -max_len=512 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz a piece closed more than once, its last append torn and mutated: the newest whole close is in force (WRITE-7)
[working-directory('fuzz')]
fuzz-tape-reclose:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-reclose -- -max_len=512 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz a piece closed more than once that lost whole sectors: gone on past and closed whole, or left as it is (WRITE-2)
[working-directory('fuzz')]
fuzz-tape-lost-end:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-lost-end -- -max_len=512 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz a follower whose reads fail and whose files are replaced and removed while the writer writes on (READ-6)
[working-directory('fuzz')]
fuzz-tape-follow-faults:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-follow-faults -- -max_len=512 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz a chain on memory tapes through writes, cuts, crashes, closes, removals and dropped fronts (REPO-1)
[working-directory('fuzz')]
fuzz-tape-stores:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-stores -- -max_len=512 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz the seal of a closed piece or chain below Integrity::Full, mutated: Full's bytes or a refusal (FMT-14)
[working-directory('fuzz')]
fuzz-tape-seal:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-seal -- -max_len=512 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape chunk blocks: reading and salvage on any bytes, a flipped bit costs one segment (FMT-3)
[working-directory('fuzz')]
fuzz-tape-chunk:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-chunk -- -max_len=262144 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape summary blocks: reading any bytes, trees built from the input read back (SUM-1)
[working-directory('fuzz')]
fuzz-tape-summary:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-summary -- -max_len=16384 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape index, close, tail and piece head blocks and the positional reader on any bytes (FMT-4, READ-1)
[working-directory('fuzz')]
fuzz-tape-index:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-index -- -max_len=65536 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape's event time codec: reads and salvage on any bytes, round trips, kernels against scalar (CODEC-2)
[working-directory('fuzz')]
fuzz-tape-times:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-times -- -max_len=65536 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape sample codecs and lz4 payloads: reading any bytes, round trips of values from the input (CODEC-1)
[working-directory('fuzz')]
fuzz-tape-samples:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-samples -- -max_len=65536 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape series tracks: track kinds from any bytes, chunk heads on grids, damaged and in any order (FMT-6)
[working-directory('fuzz')]
fuzz-tape-series:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-series -- -max_len=4096 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape's payload codec: reads and salvage on any bytes, round trips, damaged columns (CODEC-3)
[working-directory('fuzz')]
fuzz-tape-payloads:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-payloads -- -max_len=65536 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape records blocks, of data or of definitions, of hostile clock tables, record heads, lengths and coded bodies (READ-2)
[working-directory('fuzz')]
fuzz-tape-records-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-records-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape chunk blocks of a hostile head: payload offset, segment shift, column table, counts, ticks (READ-2)
[working-directory('fuzz')]
fuzz-tape-chunk-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-chunk-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape events chunks of hostile time group records, read and salvaged (READ-2)
[working-directory('fuzz')]
fuzz-tape-times-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-times-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape events chunks of hostile payload lengths, lz4 lengths and codecs, read and salvaged (READ-2)
[working-directory('fuzz')]
fuzz-tape-payloads-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-payloads-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape series chunks of hostile sample columns, counts and shapes (READ-2)
[working-directory('fuzz')]
fuzz-tape-samples-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-samples-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape series tracks of hostile periods and chunk heads of hostile grids (READ-2)
[working-directory('fuzz')]
fuzz-tape-series-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-series-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape grids: grid definitions from any bytes, tile layouts, tile numbers and boxes (FMT-15)
[working-directory('fuzz')]
fuzz-tape-grid:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-grid -- -max_len=4096 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape grid tracks of hostile axes and grid chunks of hostile tile coordinates (FMT-15)
[working-directory('fuzz')]
fuzz-tape-grid-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-grid-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape keyed state: keyed items, key ids, keyed blocks and keyed index entries from any bytes (TRACK-8)
[working-directory('fuzz')]
fuzz-tape-keyed:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-keyed -- -max_len=4096 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz a piece of keyed puts whose keyed blocks and index entries lie behind good CRCs: key lookups and resume (TRACK-8)
[working-directory('fuzz')]
fuzz-tape-keyed-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-keyed-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape levels chunks: reads of any bytes, changes written and read back, one byte flipped (TRACK-20)
[working-directory('fuzz')]
fuzz-tape-levels:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-levels -- -max_len=4096 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape levels chunks and summaries whose numbers lie behind good CRCs, every stretch read (TRACK-20)
[working-directory('fuzz')]
fuzz-tape-levels-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-levels-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape bytes tracks: values of the tracks a file of any bytes names, read whole or refused (TRACK-10)
[working-directory('fuzz')]
fuzz-tape-bytes:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-bytes -- -max_len=8192 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz a chain of bytes track values whose parts, seals and index entries lie behind good CRCs (TRACK-10)
[working-directory('fuzz')]
fuzz-tape-bytes-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-bytes-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape series chunks' flag runs on any bytes, and runs built from pushes read back (FMT-13)
[working-directory('fuzz')]
fuzz-tape-flags:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-flags -- -max_len=4096 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape series chunks of hostile flag runs, read, salvaged and summarised (FMT-13)
[working-directory('fuzz')]
fuzz-tape-flags-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-flags-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape summary blocks of a hostile head, scale or node values (READ-2)
[working-directory('fuzz')]
fuzz-tape-summary-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-summary-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape index, close, piece head and tail blocks of hostile offsets, directories and entries (READ-2)
[working-directory('fuzz')]
fuzz-tape-index-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-index-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape pieces of hostile offsets, lengths, layouts and gaps, through the positional reader and the walks (READ-2)
[working-directory('fuzz')]
fuzz-tape-reader-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-reader-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# A library has nothing to put on PATH: builds it with the deploy profile, as a dependent's release build would
install:
    cargo build --profile deploy --locked --workspace

# Bring this checkout up to main: refuses on local changes, pulls, builds
deploy:
    #!/usr/bin/env bash
    set -euo pipefail
    dirty=$(git status --porcelain)
    if [ -n "$dirty" ]; then echo "local changes, not deploying:"; echo "$dirty"; exit 1; fi
    git pull --ff-only
    just install

# Fuzz groups of puts cut at any byte: a scan, a follower and a resume take each whole or not at all (WRITE-17)
[working-directory('fuzz')]
fuzz-tape-runs:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-runs -- -max_len=64 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz runs of blocks marked FLAG_WITH_NEXT that gain or lose marks, take damage or are cut (WRITE-17)
[working-directory('fuzz')]
fuzz-tape-runs-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-runs-hostile -- -max_len=64 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10

# Fuzz ww_tape state records and their index entries lying behind good CRCs: lookups and resume (TRACK-3)
[working-directory('fuzz')]
fuzz-tape-state-hostile:
    cargo +{{ nightly }} fuzz run --target {{ fuzz_host_triple }} tape-state-hostile -- -max_len=256 -rss_limit_mb=1024 -malloc_limit_mb=128 -timeout=10
