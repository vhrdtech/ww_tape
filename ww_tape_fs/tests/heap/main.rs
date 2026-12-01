//! The heap of ww_tape_fs's readers and writers, counted by [Counting]: one binary for every heap test, each test a
//! process of its own under nextest.

use ww_tape_testalloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting::new();

mod bytes;
mod follow;
mod mapped;
