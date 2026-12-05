//! Bit summaries: what a series of bits keeps per channel and node, and how two nodes merge.

/// What one channel of a series of bits holds over a node, or over consecutive nodes merged.
///
/// A digital row draws a node from it at any zoom: [Self::state] says whether every sample was false, every sample
/// true or both; [Self::ones] gives the share of true samples; the edges say where the value first and last changed.
/// Places count samples from the node's first covered sample. A change between the last sample of one node and the
/// first sample of the next lies in neither: [Self::last] and [Self::first] show it, and [Self::merge] counts it.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct BitStats {
    /// The value of the first sample.
    pub first: bool,
    /// The value of the last sample.
    pub last: bool,
    /// Samples that are true.
    pub ones: u64,
    /// Samples that differ from the sample before them.
    pub transitions: u64,
    /// The place of the first sample that differs from the sample before it, 1 and up; 0 when none does.
    pub first_edge: u64,
    /// The place of the last such sample; 0 when none does.
    pub last_edge: u64,
}

/// Whether a node's samples were all false, all true or both.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BitState {
    /// Every sample false.
    Low,
    /// Every sample true.
    High,
    /// Samples of both values.
    Mixed,
}

impl BitStats {
    /// Whether the samples were all false, all true or both.
    pub fn state(&self) -> BitState {
        match (self.transitions, self.first) {
            (0, false) => BitState::Low,
            (0, true) => BitState::High,
            _ => BitState::Mixed,
        }
    }

    /// Merge `next` (`next_samples` samples, right after this one's `samples`) into this one. Merging in item order,
    /// one node at a time, gives the node the writer stores for them.
    ///
    /// Counts and places saturate at `u64::MAX`: a damaged block's numbers stop there instead of wrapping.
    pub fn merge(&mut self, next: &Self, samples: u64, next_samples: u64) {
        if next_samples == 0 {
            return;
        }
        if samples == 0 {
            *self = *next;
            return;
        }
        let between = self.last != next.first;
        let shifted = |place: u64| {
            if place == 0 {
                0
            } else {
                samples.saturating_add(place)
            }
        };
        if self.first_edge == 0 {
            self.first_edge = if between {
                samples
            } else {
                shifted(next.first_edge)
            };
        }
        if next.last_edge != 0 {
            self.last_edge = shifted(next.last_edge);
        } else if between {
            self.last_edge = samples;
        }
        self.ones = self.ones.saturating_add(next.ones);
        self.transitions = self
            .transitions
            .saturating_add(next.transitions)
            .saturating_add(u64::from(between));
        self.last = next.last;
    }
}
