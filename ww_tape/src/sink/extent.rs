//! One extent of a memory tape: memory of its own from the system, outside the allocator's heap where it can be.
//!
//! A chain in memory that drops its oldest pieces frees and takes extents for as long as it runs. In the heap of
//! glibc, which takes blocks of this size in once one was freed, smaller blocks land between them, and the end an
//! extent leaves unused lies where other data was, so it is resident: the process grew to about twice the bytes held.
//! A mapping takes memory only for the pages written and gives all of it back when it is dropped.

use alloc::vec::Vec;

/// Bytes that are filled and never moved.
#[derive(Debug)]
pub(super) enum Extent {
    #[cfg(not(target_arch = "wasm32"))]
    Mapped { map: memmap2::MmapMut, len: usize },
    /// Where there is nothing to map (WASM), or the system refused.
    Heap(Vec<u8>),
}

impl Extent {
    /// Room for `cap` bytes, at least. `sparse` for one that may stay part empty: the system then backs it page by
    /// page, never with a huge page that would be resident whole.
    pub(super) fn with_capacity(cap: usize, sparse: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(map) = memmap2::MmapMut::map_anon(cap) {
            #[cfg(target_os = "linux")]
            if sparse {
                // advice: a kernel without huge pages refuses it and needs none
                drop(map.advise(memmap2::Advice::NoHugePage));
            }
            return Self::Mapped { map, len: 0 };
        }
        let _ = sparse;
        Self::Heap(Vec::with_capacity(cap))
    }

    /// The bytes written.
    pub(super) fn bytes(&self) -> &[u8] {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Mapped { map, len } => map.get(..*len).unwrap_or_default(),
            Self::Heap(v) => v,
        }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Mapped { len, .. } => *len,
            Self::Heap(v) => v.len(),
        }
    }

    /// Bytes it takes more.
    pub(super) fn spare(&self) -> usize {
        let cap = match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Mapped { map, .. } => map.len(),
            Self::Heap(v) => v.capacity(),
        };
        cap.saturating_sub(self.len())
    }

    /// Append as many of `bytes` as there is room for: how many.
    pub(super) fn fill(&mut self, bytes: &[u8]) -> usize {
        let n = self.spare().min(bytes.len());
        let now = bytes.get(..n).unwrap_or_default();
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Mapped { map, len } => {
                let end = len.saturating_add(n);
                let Some(room) = map.get_mut(*len..end) else {
                    return 0;
                };
                room.copy_from_slice(now);
                *len = end;
            }
            Self::Heap(v) => v.extend_from_slice(now),
        }
        n
    }

    /// Drop every byte from `to` on.
    pub(super) fn truncate(&mut self, to: usize) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Mapped { len, .. } => *len = to.min(*len),
            Self::Heap(v) => v.truncate(to),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_fill_up_and_shorten_alike() {
        for mut e in [
            Extent::with_capacity(4096, true),
            Extent::Heap(Vec::with_capacity(4096)),
        ] {
            let cap = e.spare();
            assert!(cap >= 4096);
            assert_eq!(e.fill(b"abcdef"), 6);
            e.truncate(4);
            assert_eq!(e.fill(b"xy"), 2);
            assert_eq!(e.bytes(), b"abcdxy");
            assert_eq!(
                e.fill(&vec![1; cap]),
                cap - 6,
                "only what there is room for"
            );
            assert_eq!((e.len(), e.spare(), e.fill(b"z")), (cap, 0, 0));
        }
    }
}
