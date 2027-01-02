#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::unreachable,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "tests fail by panicking and compute expected values freely"
)]
//! Integration tests of ww_tape, through the public API.

mod appends;
mod blank_ends;
mod book;
mod book_frame;
mod book_pages;
mod bytes;
mod chain_numbers;
mod chain_removal;
mod chains;
mod check_parallel;
mod checkpoint_damaged;
mod checkpoint_full;
mod checks;
mod clock;
mod clock_owners;
mod crafted;
mod crashes;
mod cut_policy;
mod cut_progress;
mod definitions;
mod definitions_twice;
mod doc_links;
mod durable;
mod embedded;
mod end_copies;
mod ended_tracks;
mod files;
mod first_copy;
mod follow;
mod follow_faults;
mod follow_files;
mod gap_resume;
mod grid_starts;
mod grid_summaries;
mod grids;
mod groups;
mod head_copies;
mod holes;
mod index_damaged;
mod integrity;
mod iq8;
mod item_gap;
mod keyed;
mod keyed_carry;
mod keyed_carry_torn;
mod keyed_groups;
mod keys_tick;
mod keys_tick_model;
mod levels;
mod levels_old_writer;
mod lock;
mod long_bundles;
mod lost_close;
mod lost_end;
mod lost_stretches;
mod mapped;
mod media;
mod mem_pieces;
mod mux;
mod mux_async;
mod mux_bits;
mod mux_caller;
mod mux_definitions;
mod mux_grid_overviews;
mod mux_grid_summaries;
mod mux_grids;
mod mux_handles;
mod mux_items;
mod mux_leaves;
mod mux_multi;
mod mux_placing;
mod mux_resume;
mod mux_trees;
mod near_policy;
mod old_versions;
mod open_reads;
mod order;
mod order_clock;
mod order_state;
mod pages;
mod payload_check;
mod piece_labels;
mod pieces;
#[cfg(unix)]
mod pieces_left;
mod placed;
mod progress;
mod put_definitions;
mod puts;
mod quiet;
mod range_hash;
mod raw;
mod reader;
mod reclose;
mod relations;
mod remote;
mod removed;
mod reopened;
mod reserved;
mod resume;
mod sample_codecs;
mod series;
mod series_flags;
mod short_closes;
mod state_carry;
mod state_cuts;
mod state_lists;
mod state_model;
mod stretches;
mod tails;
mod track_hash;
mod unit_puts;
mod wire_line;

use ww_tape::{BlockId, SessionTag};

/// The session of blocks made by the tests.
pub(crate) const TEST_SESSION: SessionTag = SessionTag::writable(0x7465_7374);

/// Block `seq` of [TEST_SESSION].
fn id(seq: u64) -> BlockId {
    BlockId::new(TEST_SESSION, seq)
}
