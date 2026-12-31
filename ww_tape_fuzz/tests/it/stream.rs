//! A million hostile blocks per decoder group (pieces of blocks for the positional reader) from a fixed-seed xorshift
//! stream: no panic and no allocation over the cap, but the known failures. Each stream runs as 10 tests ([ten]) or,
//! where a case costs more, 40 ([forty]), each the cases of one slice of it, so no single test holds seconds of CPU on
//! a loaded machine.

use crate::Times;
use crate::known::is_known;
use ww_tape_fuzz::case::{Outcome, hex, run};
use ww_tape_fuzz::targets;

/// Inputs per decoder group: a block each.
const CASES: usize = 1_000_000;
/// Inputs of the positional reader: a piece of about 5 blocks each, so about 130,000 blocks. A piece costs about 230 us
/// in the test profile (opened as a file and as a raw medium, every entry, block and its definitions read, verified,
/// walked four ways), most of it in blake3 and lz4_flex, which the test profile leaves unoptimized.
const PIECES: usize = 25_000;
/// Inputs of the state target: a piece of about 70 blocks each. One costs about 12 ms in the test profile (the
/// lookups at four places, a resume, its close and a content hash check).
const STATE_PIECES: usize = 300;
/// Inputs of the keyed target: a piece of about 40 blocks each, looked up key by key at four places by four readers,
/// then resumed.
const KEYED_PIECES: usize = 300;
/// Inputs of the bytes target: a chain of 4 pieces and 5 values each, every value read from one reader and from a
/// reader per piece.
const BYTES_PIECES: usize = 2_000;
/// Inputs of the grid target: a block of definitions and up to 4 grid chunks each, read as blocks and as a tape.
const GRID_PIECES: usize = 100_000;
/// Inputs of the levels target: a bank, a chunk of up to 200 changes and its summary each, written, hit and read.
const LEVELS_CASES: usize = 50_000;
/// Hostile run pieces a stream checks: each opens a piece, follows a file of it and resumes it.
const RUNS_PIECES: usize = 200;
/// Bytes of each input: enough for every draw of a builder.
const INPUT_LEN: usize = 96;

/// xorshift64, from a fixed seed.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn fill(&mut self, buf: &mut [u8]) {
        for c in buf.chunks_mut(8) {
            let x = self.next().to_le_bytes();
            c.copy_from_slice(&x[..c.len()]);
        }
    }
}

/// Run `target` on shard `shard` of `shards` of the `cases` inputs of the stream seeded by `seed`: the cases
/// `shard * cases / shards .. (shard + 1) * cases / shards`. The inputs before them are drawn and skipped, so every
/// shard sees the cases it would see in one run of the whole stream.
fn stream(name: &str, target: fn(&[u8]), seed: u64, cases: usize, (shard, shards): (usize, usize)) {
    let slice = shard * cases / shards..(shard + 1) * cases / shards;
    let mut rng = XorShift(seed);
    let mut input = [0u8; INPUT_LEN];
    let mut times = Times::default();
    let mut known = 0usize;
    // unknown failures by place: how many, the first input
    let mut failures: std::collections::BTreeMap<String, (usize, String)> = Default::default();
    for case in 0..slice.end {
        rng.fill(&mut input);
        if case < slice.start {
            continue;
        }
        // short inputs too: draws past the end are 0
        let len = INPUT_LEN - (input[INPUT_LEN - 1] as usize % 32);
        let data = &input[..len];
        let (outcome, took) = run(target, data);
        times.add(took, || format!("case {case}"));
        if outcome == Outcome::Ok {
            continue;
        }
        if is_known(name, &outcome) {
            known += 1;
            continue;
        }
        let key = match &outcome {
            Outcome::Panic(at, msg) => format!("{at}: {msg}"),
            other => format!("{other:?}"),
        };
        failures.entry(key).or_insert_with(|| (0, hex(data))).0 += 1;
    }
    times.report(&format!("{name} shard {shard}"));
    eprintln!("{name} shard {shard}: {known} known failures");
    assert!(
        failures.is_empty(),
        "{name}: unknown failures (place: count, first input):\n{}",
        failures
            .iter()
            .map(|(k, (n, input))| format!("{k}: {n}, {input}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

macro_rules! streams {
    ($($test:ident: $name:literal => $target:path, $seed:literal, $cases:expr, $shards:ident;)*) => {$(
        mod $test {
            use super::*;

            fn shard(k: usize) {
                stream($name, $target, $seed, $cases, (k, SHARDS));
            }

            $shards!();
        }
    )*};
}

/// One test per shard, `shard_<k>`, and their count, `SHARDS`.
macro_rules! shards {
    ($($test:ident $k:literal),*) => {
        const SHARDS: usize = [$($k),*].len();
        $(
            #[test]
            fn $test() {
                shard($k);
            }
        )*
    };
}

/// 10 shards of a stream.
macro_rules! ten {
    () => {
        shards!(shard_0 0, shard_1 1, shard_2 2, shard_3 3, shard_4 4, shard_5 5, shard_6 6, shard_7 7, shard_8 8, shard_9 9);
    };
}

/// 40 shards of a stream whose cases cost more: 10 would hold seconds of CPU each.
macro_rules! forty {
    () => {
        shards!(shard_0 0, shard_1 1, shard_2 2, shard_3 3, shard_4 4, shard_5 5, shard_6 6, shard_7 7, shard_8 8, shard_9 9, shard_10 10, shard_11 11, shard_12 12, shard_13 13, shard_14 14, shard_15 15, shard_16 16, shard_17 17, shard_18 18, shard_19 19, shard_20 20, shard_21 21, shard_22 22, shard_23 23, shard_24 24, shard_25 25, shard_26 26, shard_27 27, shard_28 28, shard_29 29, shard_30 30, shard_31 31, shard_32 32, shard_33 33, shard_34 34, shard_35 35, shard_36 36, shard_37 37, shard_38 38, shard_39 39);
    };
}

streams! {
    records_hostile_stream: "tape-records-hostile" => targets::records_hostile, 0x9e37_79b9_7f4a_7c15, CASES, ten;
    chunk_hostile_stream: "tape-chunk-hostile" => targets::chunk_hostile, 0xbf58_476d_1ce4_e5b9, CASES, ten;
    times_hostile_stream: "tape-times-hostile" => targets::times_hostile, 0x94d0_49bb_1331_11eb, CASES, ten;
    payloads_hostile_stream: "tape-payloads-hostile" => targets::payloads_hostile, 0x2545_f491_4f6c_dd1d, CASES, ten;
    samples_hostile_stream: "tape-samples-hostile" => targets::samples_hostile, 0x6a09_e667_f3bc_c908, CASES, ten;
    series_hostile_stream: "tape-series-hostile" => targets::series_hostile, 0xbb67_ae85_84ca_a73b, CASES, forty;
    summary_hostile_stream: "tape-summary-hostile" => targets::summary_hostile, 0x3c6e_f372_fe94_f82b, CASES, ten;
    index_hostile_stream: "tape-index-hostile" => targets::index_hostile, 0xa54f_f53a_5f1d_36f1, CASES, ten;
    reader_hostile_stream: "tape-reader-hostile" => targets::reader_hostile, 0x510e_527f_ade6_82d1, PIECES, ten;
    state_hostile_stream: "tape-state-hostile" => targets::state_hostile, 0x9b05_688c_2b3e_6c1f, STATE_PIECES, ten;
    flags_hostile_stream: "tape-flags-hostile" => targets::flags_hostile, 0x1f83_d9ab_fb41_bd6b, CASES, forty;
    grid_hostile_stream: "tape-grid-hostile" => targets::grid_hostile, 0x5be0_cd19_137e_2179, GRID_PIECES, ten;
    keyed_hostile_stream: "tape-keyed-hostile" => targets::keyed_hostile, 0xcbbb_9d5d_c105_9ed8, KEYED_PIECES, ten;
    runs_hostile_stream: "tape-runs-hostile" => targets::runs_hostile, 0x2f1e_8a3b_c4d5_6e7f, RUNS_PIECES, ten;
    bytes_hostile_stream: "tape-bytes-hostile" => targets::bytes_hostile, 0x7137_449e_d5a7_9f3c, BYTES_PIECES, ten;
    levels_hostile_stream: "tape-levels-hostile" => targets::levels_hostile, 0xe9b5_dba5_8189_dbbc, LEVELS_CASES, ten;
}
