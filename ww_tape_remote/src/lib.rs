//! Tapes of another machine, read as if they lay on this one: a [ByteSource](ww_tape::ByteSource) over a transport the
//! application brings and a block cache on this machine's disk.
//!
//! The other machine is called the **home** here.
//!
//! - [Transport] is what the application implements: list the files, wait for a change, fetch a range. This crate names
//!   no network and needs no async runtime.
//! - [BlockCache] is a folder that keeps the blocks fetched, under one limit ([cache]).
//! - [RemoteFolder] joins the two and runs the threads that fetch.
//! - [RemoteFile] is one file of it, read with [Reading::Wait] or [Reading::Present]. A
//!   [MappedTape](ww_tape_fs::mapped::MappedTape) maps it as the cache holds it.
//! - [RemoteChain] is what a [ChainFollower](ww_tape_fs::follow::ChainFollower) follows: a chain that grows there.
//!
//! # What a read promises
//!
//! - **A hole is never read as zeros.** A block of the cache is here only where the hash kept of it says so, and it is
//!   checked against that hash on its first use after the file was opened. A short answer of the transport is an error.
//!   The tape's own CRCs come on top.
//! - **[Reading::Present] never waits for the transport**, nor for a thread that does: the state all threads share is
//!   locked for memory work alone. It reads this machine's disk.
//! - **The length shown is final, and its new bytes are here.** A growth is fetched first, then shown
//!   ([RemoteFile::status]), so a follower that refreshes reads it at once. The bytes a file had when it was opened are
//!   fetched as they are read.
//! - **A replaced file stays what it was.** It is a new [Generation] with a place of its own in the cache; the old one
//!   reads on as far as it is here ([Standing::Replaced]).
//! - **An error of the link is no damage** ([RemoteError]).
//! - **What was read before reads without the home**, also in a folder opened while it is not reached
//!   ([RemoteFolder::open]): the cache keeps the list of files too.
//!
//! # Blocks and ranges
//!
//! A read fetches whole blocks of [BLOCK_LEN], which suits a reader that goes on in order. A reader that knows which places it
//! will read, from an index, names them first with [RemoteFile::ask_ranges]: only those bytes are fetched, many ranges in one
//! request where the transport takes them ([Transport::ranges_max]). A read of bytes that are on their way so asks for no
//! block.
//!
//! # Order
//!
//! What a [View] shows goes first, its newest ask before the older ones, then what a waiting read needs, then growth.
//! A block nobody wants any more is not fetched: the view was renewed or dropped, or the read gave up.
//!
//! # Caps
//!
//! | Cap | What it bounds |
//! |---|---|
//! | [FILES_LISTED_MAX], [NAME_LEN_MAX], [GENERATION_LEN_MAX], [FILE_LEN_MAX] | a listing |
//! | [RemoteOptions::in_flight_max], [RemoteOptions::request_len_max] | the requests under way and their buffers |
//! | [RANGES_MAX], [ANSWER_LEN_MAX] | the ranges of one request and the bytes of its answer |
//! | [HELD_RANGES_LEN_MAX] | the ranges in memory because the cache doesn't keep them |
//! | [HELD_BLOCKS_MAX] | the blocks in memory because the cache doesn't keep them |
//! | the limit of [BlockCache::open] | the blocks on disk |

#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::arithmetic_side_effects,
        reason = "tests fail by panicking and compute expected values freely"
    )
)]

mod blocks;
pub mod cache;
mod chain;
mod error;
mod file;
mod folder;
#[cfg(any(unix, windows))]
mod mapped;
mod pieces;
mod serve;
mod state;
mod transport;

pub use blocks::BLOCK_LEN;
pub use cache::{BlockCache, CacheError, CacheUse};
pub use chain::{RemoteChain, RemoteWake};
pub use error::RemoteError;
pub use file::{Reading, RemoteFile};
pub use folder::{
    FileStatus, News, OnNews, RemoteFolder, RemoteOptions, RemoteStats, Standing, View,
};
pub use serve::{ANSWER_LEN_MAX, RANGES_MAX, RangesRefused, check_ranges};
pub use state::{HELD_BLOCKS_MAX, HELD_RANGES_LEN_MAX};
pub use transport::{
    ChangeMark, FILE_LEN_MAX, FILES_LISTED_MAX, GENERATION_LEN_MAX, Generation, ListedFile,
    Listing, ListingRefused, NAME_LEN_MAX, Transport, TransportError,
};
