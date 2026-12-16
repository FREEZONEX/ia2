//! Sparse defaults, dense instances. A region stores initialized cells at
//! their final slot numbers. Gaps are known zeros. No VM or debug address
//! is translated when a program starts or an array is restored.
use std::ops::{Index, IndexMut, Range};

#[derive(Debug, Default)]
struct Region {
    start: usize,
    values: Vec<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct Initial {
    prior: Vec<Region>,
    last: Region,
    materialized: bool,
}

impl Initial {
    pub fn len(&self) -> usize {
        self.last.start + self.last.values.len()
    }

    pub fn push(&mut self, bits: u64) {
        self.last.values.push(bits);
    }

    /// Storage and expansion limits are checked on the logical length,
    /// regardless of whether a zero run needs physical storage.
    pub fn grow(&mut self, len: usize, bits: u64) {
        let extra = len - self.len();
        if bits == 0 && extra >= 256 && !self.materialized {
            self.prior.push(std::mem::replace(
                &mut self.last,
                Region {
                    start: len,
                    values: Vec::new(),
                },
            ));
        } else {
            self.last.values.resize(len - self.last.start, bits);
        }
    }

    pub fn truncate(&mut self, len: usize) {
        debug_assert!(len <= self.len());
        while self.last.start > len {
            self.last = self.prior.pop().expect("first region begins at slot zero");
        }
        self.last.values.resize(len - self.last.start, 0);
    }

    pub fn get(&self, i: usize) -> Option<&u64> {
        if i >= self.last.start {
            return self.last.values.get(i - self.last.start);
        }
        let n = self.prior.partition_point(|r| r.start <= i);
        let region = &self.prior[n - 1];
        Some(region.values.get(i - region.start).unwrap_or(&0))
    }

    /// A nested initializer can copy across several gaps. Switch to a
    /// contiguous buffer once. Later declarations cannot force repeated
    /// expansion of the same prefix.
    pub fn dense(&mut self) -> &mut Vec<u64> {
        if !self.prior.is_empty() {
            self.last = Region {
                start: 0,
                values: self.instantiate(),
            };
            self.prior.clear();
            self.materialized = true;
        }
        &mut self.last.values
    }

    /// Fill in address order before scanning, including the gaps.
    pub fn instantiate(&self) -> Vec<u64> {
        if self.prior.is_empty() {
            return self.last.values.clone();
        }
        let mut cells = Vec::with_capacity(self.len());
        for region in self.prior.iter().chain([&self.last]) {
            cells.resize(region.start, 0);
            cells.extend_from_slice(&region.values);
        }
        cells
    }

    /// Restore exactly the requested cells, without allocating. A range
    /// can start or end inside either a stored prefix or its zero tail.
    pub fn restore(&self, cells: &mut [u64], range: Range<usize>) {
        if range.start >= self.last.start {
            let local = range.start - self.last.start..range.end - self.last.start;
            cells[range].copy_from_slice(&self.last.values[local]);
            return;
        }
        let first = self
            .prior
            .partition_point(|r| r.start + r.values.len() <= range.start);
        let mut cursor = range.start;
        for region in self.prior[first..].iter().chain([&self.last]) {
            if region.start >= range.end {
                break;
            }
            let from = range.start.max(region.start);
            let to = range.end.min(region.start + region.values.len());
            cells[cursor..from].fill(0);
            cells[from..to].copy_from_slice(&region.values[from - region.start..to - region.start]);
            cursor = to;
        }
        cells[cursor..range.end].fill(0);
    }

    /// When a span crosses a region boundary the caller falls back to
    /// comparing individual cells. Identical stored prefixes of the same
    /// length imply identical defaults, including any trailing zeros.
    pub fn same(&self, a: usize, b: usize, len: usize) -> bool {
        self.prefix(a, len)
            .is_some_and(|left| self.prefix(b, len) == Some(left))
    }

    fn prefix(&self, start: usize, len: usize) -> Option<&[u64]> {
        let region = if start >= self.last.start {
            &self.last
        } else {
            let n = self.prior.partition_point(|r| r.start <= start);
            if self.prior.get(n).unwrap_or(&self.last).start < start + len {
                return None;
            }
            &self.prior[n - 1]
        };
        let from = (start - region.start).min(region.values.len());
        Some(&region.values[from..(from + len).min(region.values.len())])
    }
}

impl Index<usize> for Initial {
    type Output = u64;
    fn index(&self, slot: usize) -> &u64 {
        self.get(slot).expect("allocated slot")
    }
}
impl IndexMut<usize> for Initial {
    fn index_mut(&mut self, slot: usize) -> &mut u64 {
        if slot < self.last.start {
            return &mut self.dense()[slot];
        }
        &mut self.last.values[slot - self.last.start]
    }
}
