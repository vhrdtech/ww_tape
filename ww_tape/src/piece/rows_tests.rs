use super::*;
use crate::piece::{CloseReason, ContentHash, TrackHash};
use crate::{ItemNum, TrackNum};

/// The row of track `id` with `records` records.
fn row(id: u64, records: u64) -> TrackRange {
    TrackRange {
        track_id: TrackId::new(id),
        track_number: TrackNum::try_new(u32::try_from(id).unwrap()).unwrap(),
        chunks: 0,
        first_item: ItemNum::new(0),
        items: 0,
        first_tick: 0,
        last_tick: 0,
        latest_end: 0,
        owner: OwnerId::NONE,
        hash: TrackHash::START,
        records,
        incomplete: false,
    }
}

fn close(short: Option<ShortClose>) -> Close {
    Close {
        reason: CloseReason::Closed,
        hash: ContentHash::default(),
        checkpoint: None,
        final_index: None,
        final_unknown: None,
        prev: None,
        summary: None,
        ident: None,
        next: None,
        unlisted_keys_unknown: false,
        short,
    }
}

/// How many closes the rows of close `n` are read from after it.
fn walk(mut n: u32) -> u32 {
    let mut steps = 0;
    while let Some(base) = base_of(n) {
        assert!(base < n);
        n = base;
        steps += 1;
    }
    assert_eq!(n, 0, "a walk ends at the full close");
    steps
}

#[test]
fn a_walk_meets_at_most_15_closes_a_digit() {
    assert_eq!(
        [1, 15, 16, 17, 32, 33, 256].map(base_of),
        [0, 14, 0, 16, 16, 32, 0].map(Some)
    );
    for n in 0..100_000u32 {
        let digits = n.bit_width().div_ceil(DIGIT_BITS);
        assert!(walk(n) <= digits * (RADIX - 1), "close {n}");
    }
    assert!((1..=5000).map(walk).max() <= Some(60));
    assert_eq!(walk(u32::MAX), 120);
}

/// Closes 1 to 600, each after a new track and a change of track 1: rows taken as written and rows gathered back from
/// the newest are the rows of the piece, and a close holds what changed.
#[test]
fn rows_gathered_back_are_those_of_the_piece() {
    let mut now = vec![row(1, 0)];
    let mut known = CloseRows::full(0, now.clone());
    let mut closes = vec![(close(None), now.clone())];
    let mut written = 0;
    for n in 1..=600u32 {
        now[0].records = u64::from(n);
        now.push(row(u64::from(n) + 1, 1));
        let (short, held) = known.short_to(&now).unwrap();
        assert_eq!(short.number, n);
        assert_eq!(short.base, u64::from(base_of(n).unwrap()));
        let c = close(Some(short));
        written += held.len();
        assert!(known.take(u64::from(n), &c, held.clone()));
        closes.push((c, held.clone()));

        let mut g = Gathered::from(u64::from(n), short, &held);
        while let Some(at) = g.next() {
            let (c, rows) = &closes[usize::try_from(at).unwrap()];
            assert!(g.take(c, rows.iter().copied()));
        }
        let whole = g.whole().unwrap();
        assert!(whole.rows().eq(now.iter().copied()), "close {n}");
        assert_eq!(whole.chain, known.chain);
    }
    // full closes hold 181,500 rows
    assert!(written < 600 * 2 * 3, "{written} rows");
}

#[test]
fn rows_of_a_close_that_rests_on_another_are_refused() {
    let mut known = CloseRows::full(10, [row(1, 0)]);
    let (short, held) = known.short_to(&[row(1, 1)]).unwrap();
    let elsewhere = ShortClose { base: 11, ..short };
    assert!(
        !known
            .clone()
            .take(20, &close(Some(elsewhere)), held.clone())
    );
    let more = ShortClose { tracks: 2, ..short };
    assert!(!known.clone().take(20, &close(Some(more)), held.clone()));
    assert!(known.take(20, &close(Some(short)), held.clone()));

    let mut g = Gathered::from(20, more, &held);
    assert!(g.take(&close(None), [row(1, 0)]));
    assert!(g.whole().is_none(), "a track is missing");
    let mut g = Gathered::from(20, short, &held);
    assert!(!g.take(&close(Some(short)), held), "a full close is named");
    assert!(
        known.short_to(&[]).is_none(),
        "a track gone takes a full close"
    );
}
