#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "tests fail by panicking and compute expected values freely"
)]
//! The heap of ww_tape_codecs' column encoders, counted by [Counting]: one binary for every heap test, each test a
//! process of its own under nextest.

use ww_tape_testalloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting::new();

mod groups;
