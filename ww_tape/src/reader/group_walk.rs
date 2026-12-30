//! Whether the group of puts ([TapeWriter::put_group](crate::TapeWriter::put_group)) a block is of reads whole, asked
//! by a lookup for each record it takes and walked over the piece's index once.
//!
//! The group of a block is the block, the blocks before it back to its first one
//! ([FLAG_GROUP_START](crate::FLAG_GROUP_START)), and when the block is marked
//! [FLAG_WITH_NEXT](crate::FLAG_WITH_NEXT), the blocks after it up to the first unmarked one, each linked to the one
//! before by the rule a resume keeps too ([crate::group_marks]). It is no group a writer makes when a block of it
//! doesn't read, when its first block is missing, or past [RUN_BLOCKS_MAX] blocks after the one asked about.
//!
//! The two ways from a block are walked and remembered apart, since what one proves of a block it says nothing of for
//! the other: damage after a block leaves its way back whole. Each block passed on a way keeps how that way ends, or
//! where the walk stopped and how many blocks on, so the next walk to pass it jumps there. A walk stopped by the
//! budget or by [RUN_BLOCKS_MAX] proves no end, and none is remembered.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use super::state::StateIndex;
use crate::RUN_BLOCKS_MAX;
use crate::group_marks::{Link, Marks, link};
use crate::index::IndexEntry;

/// Whether a block's group reads.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Group {
    /// Every block of it reads
    Whole,
    /// One doesn't, or the blocks make no group
    Bad,
    /// The lookup's budget ran out before the group's end
    Spent,
}

/// What reading a block for its marks gave.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Marks(Marks),
    /// It doesn't read
    Bad,
    /// The budget has no room for it
    Spent,
}

/// A block that read, on a walk.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct At {
    offset: u64,
    len: u32,
    marks: Marks,
}

impl At {
    pub(super) fn new(e: &IndexEntry, marks: Marks) -> Self {
        Self {
            offset: e.offset,
            len: e.len,
            marks,
        }
    }

    /// What a walk remembers it under: entries that lie may give one offset two lengths.
    fn key(&self) -> (u64, u32) {
        (self.offset, self.len)
    }
}

/// What is known of the way from a block.
#[derive(Copy, Clone, Debug)]
enum Way {
    /// The group ends whole this many blocks on
    Ends(usize),
    /// The group breaks on the way
    Broken,
    /// Linked blocks lead to this one, this many on, at least 1; not known how it goes on from there
    To(At, usize),
}

/// The block after another on a way.
enum Step {
    /// None: the group ends whole here
    End,
    To(At),
    /// The link is broken, or the next block missing or damaged
    Broken,
    Spent,
    /// There is one, past the blocks the walk may take; not read
    TooFar,
}

/// Where a walk ended.
enum Walked {
    Ends(usize),
    Bad,
    Spent,
}

/// The ways of one direction walked so far, by block.
#[derive(Debug, Default)]
struct Ways {
    known: BTreeMap<(u64, u32), Way>,
    /// Blocks and jumps taken over all walks
    #[cfg(test)]
    steps: u64,
}

impl Ways {
    /// Walk from `from` at most `blocks_max` blocks on, `step` giving the next block: it is asked only from blocks
    /// whose way isn't known, with whether the walk has taken all it may.
    fn walk<E>(
        &mut self,
        from: At,
        blocks_max: usize,
        mut step: impl FnMut(At, bool) -> Result<Step, E>,
    ) -> Result<Walked, E> {
        let (mut at, mut n) = (from, 0usize);
        let mut passed: Vec<((u64, u32), usize)> = Vec::new();
        let walked = loop {
            #[cfg(test)]
            {
                self.steps += 1;
            }
            if n > blocks_max {
                break Walked::Bad;
            }
            passed.push((at.key(), n));
            match self.known.get(&at.key()) {
                Some(Way::Ends(more)) => {
                    n = n.saturating_add(*more);
                    break Walked::Ends(n);
                }
                Some(Way::Broken) => {
                    self.keep(&passed, |_| Some(Way::Broken));
                    return Ok(Walked::Bad);
                }
                Some(Way::To(to, more)) => {
                    at = *to;
                    n = n.saturating_add(*more);
                }
                None => match step(at, n >= blocks_max)? {
                    Step::End => break Walked::Ends(n),
                    Step::To(next) => {
                        at = next;
                        n = n.saturating_add(1);
                    }
                    Step::Broken => {
                        self.keep(&passed, |_| Some(Way::Broken));
                        return Ok(Walked::Bad);
                    }
                    Step::Spent => break Walked::Spent,
                    Step::TooFar => break Walked::Bad,
                },
            }
        };
        match walked {
            Walked::Ends(end) => {
                self.keep(&passed, |n| Some(Way::Ends(end.saturating_sub(n))));
                Ok(if end > blocks_max {
                    Walked::Bad
                } else {
                    Walked::Ends(end)
                })
            }
            stopped => {
                self.keep(&passed, |k| {
                    let more = n.saturating_sub(k);
                    (more > 0).then_some(Way::To(at, more))
                });
                Ok(stopped)
            }
        }
    }

    /// Remember `way` of each block of `passed`, given how many blocks on the walk met it.
    fn keep(&mut self, passed: &[((u64, u32), usize)], way: impl Fn(usize) -> Option<Way>) {
        for (key, n) in passed {
            if let Some(way) = way(*n) {
                self.known.insert(*key, way);
            }
        }
    }
}

/// The groups a lookup walked in one piece.
#[derive(Debug, Default)]
pub(super) struct Groups {
    back: Ways,
    on: Ways,
}

impl Groups {
    /// Whether the group of block `from`, itself of a group, reads whole: `ix` holds every state entry of the piece,
    /// and `seen` reads a block, the same each time it is asked for one.
    pub(super) fn read<E>(
        &mut self,
        ix: &StateIndex,
        from: At,
        mut seen: impl FnMut(&IndexEntry) -> Result<Seen, E>,
    ) -> Result<Group, E> {
        let back = self.back.walk(from, RUN_BLOCKS_MAX, |at, full| {
            if at.marks.start {
                return Ok(Step::End);
            }
            let Some(prev) = ix.puts_before(at.offset) else {
                return Ok(Step::Broken);
            };
            if full {
                return Ok(Step::TooFar);
            }
            Ok(match seen(prev)? {
                Seen::Marks(m) if link(Some(m), Some(at.marks)) == Link::Within => {
                    Step::To(At::new(prev, m))
                }
                Seen::Spent => Step::Spent,
                Seen::Marks(_) | Seen::Bad => Step::Broken,
            })
        })?;
        let before = match back {
            Walked::Ends(n) => n,
            Walked::Bad => return Ok(Group::Bad),
            Walked::Spent => return Ok(Group::Spent),
        };
        let left = RUN_BLOCKS_MAX.saturating_sub(before);
        let on = self.on.walk(from, left, |at, full| {
            if !at.marks.with_next {
                return Ok(Step::End);
            }
            let Some(next) = ix.puts_at(at.offset.saturating_add(u64::from(at.len))) else {
                // no block of puts goes on: the run ends with a block of another kind
                return Ok(Step::End);
            };
            if full {
                return Ok(Step::TooFar);
            }
            Ok(match seen(next)? {
                Seen::Marks(m) if link(Some(at.marks), Some(m)) == Link::Within => {
                    Step::To(At::new(next, m))
                }
                Seen::Spent => Step::Spent,
                Seen::Marks(_) | Seen::Bad => Step::Broken,
            })
        })?;
        Ok(match on {
            Walked::Ends(_) => Group::Whole,
            Walked::Bad => Group::Bad,
            Walked::Spent => Group::Spent,
        })
    }

    /// The blocks and jumps taken over all walks: the work, which must not grow with records times blocks.
    #[cfg(test)]
    pub(super) fn steps(&self) -> u64 {
        self.back.steps + self.on.steps
    }
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeSet;
    use core::convert::Infallible;

    use super::*;
    use crate::state::Slot;
    use crate::{TrackNum, reader::state::tests::entry};

    const FIRST: u8 = 0b011;
    const MIDDLE: u8 = 0b010;
    const LAST: u8 = 0b000;
    /// A block of puts of no group
    const PUTS: u8 = 0b100;

    fn marks(m: u8) -> Marks {
        Marks {
            group: m & 0b100 == 0,
            start: m & 0b001 != 0,
            with_next: m & 0b010 != 0,
        }
    }

    /// Blocks of puts as (offset, length, marks), None for one that doesn't read.
    struct Blocks {
        ix: StateIndex,
        list: Vec<(IndexEntry, Option<Marks>)>,
    }

    impl Blocks {
        fn new(blocks: impl IntoIterator<Item = (u64, u32, Option<u8>)>) -> Self {
            let slot = Slot::State {
                track: TrackNum::new(5),
            };
            let mut entries = Vec::new();
            let mut list = Vec::new();
            for (offset, len, m) in blocks {
                let (mut e, s) = entry(offset, slot, b"x");
                (e.len, e.repeat) = (len, true);
                entries.push((e, s));
                list.push((e, m.map(marks)));
            }
            list.sort_by_key(|(e, _)| e.offset);
            Self {
                ix: StateIndex::new(entries),
                list,
            }
        }

        /// Blocks of 10 bytes one after the other.
        fn row(of: impl IntoIterator<Item = Option<u8>>) -> Self {
            Self::new((0u64..).zip(of).map(|(n, m)| (n * 10, 10, m)))
        }

        fn marks(&self, offset: u64) -> Option<Marks> {
            let k = self.list.binary_search_by_key(&offset, |(e, _)| e.offset);
            self.list[k.unwrap()].1
        }
    }

    /// A lookup's reads: each block costs one of `left` once.
    struct Budget<'b> {
        blocks: &'b Blocks,
        read: BTreeSet<u64>,
        left: usize,
    }

    impl Budget<'_> {
        fn seen(&mut self, e: &IndexEntry) -> Seen {
            if !self.read.contains(&e.offset) {
                if self.left == 0 {
                    return Seen::Spent;
                }
                self.left -= 1;
                self.read.insert(e.offset);
            }
            self.blocks.marks(e.offset).map_or(Seen::Bad, Seen::Marks)
        }
    }

    /// The walk that remembers nothing: what each answer must equal.
    fn plain(b: &mut Budget<'_>, e: &IndexEntry, mine: Marks) -> Group {
        let ix = &b.blocks.ix;
        let mut steps = 0;
        let (mut at, mut cur) = (e.offset, mine);
        while !cur.start {
            let Some(prev) = ix.puts_before(at) else {
                return Group::Bad;
            };
            steps += 1;
            if steps > RUN_BLOCKS_MAX {
                return Group::Bad;
            }
            match b.seen(prev) {
                Seen::Spent => return Group::Spent,
                Seen::Marks(p) if link(Some(p), Some(cur)) == Link::Within => {
                    (at, cur) = (prev.offset, p);
                }
                _ => return Group::Bad,
            }
        }
        let (mut end, mut cur) = (e.offset + u64::from(e.len), mine);
        while cur.with_next {
            let Some(next) = ix.puts_at(end) else {
                return Group::Whole;
            };
            steps += 1;
            if steps > RUN_BLOCKS_MAX {
                return Group::Bad;
            }
            match b.seen(next) {
                Seen::Spent => return Group::Spent,
                Seen::Marks(n) if link(Some(cur), Some(n)) == Link::Within => cur = n,
                _ => return Group::Bad,
            }
            end = next.offset + u64::from(next.len);
        }
        Group::Whole
    }

    /// Ask one lookup of budget `left` for the group of each block of `order` that reads, and compare with [plain]:
    /// the answers, what is read and what is spent. The steps taken and the answers.
    fn compare(
        blocks: &Blocks,
        order: impl Iterator<Item = usize>,
        left: usize,
    ) -> (u64, Vec<Group>) {
        let budget = || Budget {
            blocks,
            read: BTreeSet::new(),
            left,
        };
        let (mut a, mut b) = (budget(), budget());
        let mut groups = Groups::default();
        let mut out = Vec::new();
        for k in order {
            let (e, _) = &blocks.list[k];
            let seen = a.seen(e);
            assert_eq!(seen, b.seen(e));
            let Seen::Marks(m) = seen else { continue };
            if !m.group {
                continue;
            }
            let got = groups.read(&blocks.ix, At::new(e, m), |e| {
                Ok::<_, Infallible>(a.seen(e))
            });
            let Ok(got) = got;
            assert_eq!(got, plain(&mut b, e, m), "block {k} of {:?}", blocks.list);
            assert_eq!((&a.read, a.left), (&b.read, b.left), "block {k}: reads");
            out.push(got);
        }
        (groups.steps(), out)
    }

    /// The orders a lookup may ask in: up, down, and hopping.
    fn orders(n: usize) -> [Vec<usize>; 3] {
        let hop = (0..n).map(|k| k * 7919 % n).collect();
        [(0..n).collect(), (0..n).rev().collect(), hop]
    }

    fn group(n: usize) -> Vec<Option<u8>> {
        let mut g = alloc::vec![Some(MIDDLE); n];
        g[0] = Some(FIRST);
        g[n - 1] = Some(LAST);
        g
    }

    /// Whole, damaged and torn groups between others, asked from each of their blocks.
    #[test]
    fn each_block_gets_the_answer_of_a_walk_of_its_own() {
        for gone in 0..7 {
            let mut damaged = group(7);
            damaged[gone] = None;
            let mut forged = group(7);
            forged[gone] = Some(PUTS);
            let mut twice = group(7);
            twice[gone] = Some(FIRST);
            for middle in [damaged, forged, twice, group(7)[gone..].to_vec()] {
                let row = [group(4), middle, group(5)].concat();
                let n = row.len();
                let blocks = Blocks::row(row);
                for order in orders(n) {
                    let (_, all) = compare(&blocks, order.into_iter(), usize::MAX);
                    assert!(all.iter().filter(|g| **g == Group::Whole).count() >= 5);
                }
            }
        }
        // the end missing: the run ends with a block of another kind, and the group is whole
        let blocks = Blocks::row(group(7)[..5].to_vec());
        let (_, all) = compare(&blocks, 0..5, usize::MAX);
        assert_eq!(all, [Group::Whole; 5]);
    }

    /// Random marks, and lengths that lie so that blocks overlap, under any budget: the budget's answer is given
    /// where it runs out and is never remembered as damage.
    #[test]
    fn random_blocks_get_the_same_answers() {
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut below = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut found = [0usize; 3];
        for _ in 0..20_000 {
            let n = 2 + below(12);
            let lying = below(2) == 0;
            let blocks = Blocks::new((0..n).map(|k| {
                let m = match below(20) {
                    0 => None,
                    1 => Some(PUTS),
                    2 => Some(PUTS | MIDDLE),
                    3..=6 => Some(FIRST),
                    7..=9 => Some(LAST),
                    _ => Some(MIDDLE),
                };
                let len = if lying { 1 + below(3) } else { 1 };
                (k, u32::try_from(len).unwrap(), m)
            }));
            let left = if below(2) == 0 { n } else { below(n) };
            let asks: Vec<usize> = (0..2 * n)
                .map(|_| usize::try_from(below(n)).unwrap())
                .collect();
            let left = usize::try_from(left).unwrap();
            for g in compare(&blocks, asks.into_iter(), left).1 {
                found[g as usize] += 1;
            }
        }
        assert!(found.iter().all(|n| *n > 1000), "{found:?}");
    }

    /// Groups at the most blocks a walk takes and past it, damaged ones too, from each of their blocks: the same
    /// answers.
    #[test]
    fn groups_about_the_longest_get_the_same_answers() {
        for n in [RUN_BLOCKS_MAX, RUN_BLOCKS_MAX + 1, RUN_BLOCKS_MAX + 2] {
            let whole = n <= RUN_BLOCKS_MAX + 1;
            let blocks = Blocks::row(group(n));
            // the blocks about both ends and the middle: the plain walk takes n steps for each
            let near = |k: &usize| *k < 3 || *k > n - 4 || k.abs_diff(n / 2) < 2;
            for order in orders(n) {
                let (_, all) = compare(&blocks, order.into_iter().filter(near), usize::MAX);
                assert!(all.iter().all(|g| (*g == Group::Whole) == whole), "{n}");
            }
        }
    }

    /// The work of asking from every block grows with the blocks, not with their square: whole groups, one with a
    /// block that doesn't read, one far too long, one without a start.
    #[test]
    fn a_group_is_walked_once() {
        let mut damaged = group(4000);
        damaged[2000] = None;
        let mut headless = group(20_000);
        headless[0] = Some(MIDDLE);
        for row in [group(4000), damaged, group(20_000), headless] {
            let n = row.len();
            let blocks = Blocks::row(row);
            for order in orders(n) {
                let mut groups = Groups::default();
                for k in order {
                    let (e, Some(m)) = &blocks.list[k] else {
                        continue;
                    };
                    let Ok(_) = groups.read(&blocks.ix, At::new(e, *m), |e| {
                        let seen = blocks.marks(e.offset).map_or(Seen::Bad, Seen::Marks);
                        Ok::<_, Infallible>(seen)
                    });
                }
                let steps = groups.steps();
                assert!(steps <= 12 * n as u64, "{steps} steps for {n} blocks");
            }
        }
    }
}
