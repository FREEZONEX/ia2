//! Incremental assignment for large, disjoint blocks. The compiler has
//! identified the direct writes. Indexed scalar stores go in one VM log.
//! A cursor belongs to an instruction, not a scan. Branches can skip a
//! copy for arbitrarily long, and a loop can execute it many times.

use crate::program::Reg;

// One fixed 512-byte history per VM with eligible copies, shared by
// all of its cursors. Dense updates prefer a contiguous transfer.
const WINDOW: usize = 256;
// Cursor zero is always stale, even immediately after a reset.
const FIRST: u64 = WINDOW as u64 + 1;

/// One immutable plan per assignment. A fixed offset may have been
/// written on either side, even when this instruction was skipped.
#[derive(Debug)]
pub(crate) struct CopyPlan {
    pub equal_defaults: bool,
    pub fixed: Box<[Reg]>,
}

pub(crate) fn sparse_limit(words: Reg) -> usize {
    WINDOW.min(usize::from(words) / 12)
}

pub(crate) struct Changes {
    slots: [Reg; WINDOW],
    next: u64,
    cursors: Box<[u64]>,
}

impl Changes {
    pub(crate) fn new(plans: &[CopyPlan]) -> Option<Box<Self>> {
        (!plans.is_empty()).then(|| {
            Box::new(Self {
                slots: [0; WINDOW],
                next: FIRST,
                // Equal images only need to replay writes since startup.
                cursors: plans
                    .iter()
                    .map(|plan| if plan.equal_defaults { FIRST } else { 0 })
                    .collect(),
            })
        })
    }

    #[inline]
    pub(crate) fn record(&mut self, slot: Reg) {
        if self.next == u64::MAX {
            self.cursors.fill(0);
            self.next = FIRST;
        }
        self.slots[self.next as usize % WINDOW] = slot;
        self.next += 1;
    }

    pub(crate) fn record_range(&mut self, start: usize, count: usize, stride: usize) {
        if count > WINDOW {
            // No live cursor could replay a sweep this wide.
            self.cursors.fill(0);
        } else {
            for i in 0..count {
                self.record((start + i * stride) as Reg);
            }
        }
    }

    pub(crate) fn sync(
        &mut self,
        cells: &mut [u64],
        cursor: Reg,
        dst: Reg,
        src: Reg,
        words: Reg,
        fixed: &[Reg],
    ) {
        let start = std::mem::replace(&mut self.cursors[cursor as usize], self.next);
        // Count repeated stores too. Dense updates cost less as a single copy.
        if self.next - start > sparse_limit(words).saturating_sub(fixed.len()) as u64 {
            let s = src as usize;
            cells.copy_within(s..s + words as usize, dst as usize);
            return;
        }
        for &offset in fixed {
            cells[(dst + offset) as usize] = cells[(src + offset) as usize];
        }
        for n in start..self.next {
            let slot = self.slots[n as usize % WINDOW];
            // Either end may have been written. Always take the latest
            // value from the source, including on repeated writes.
            let offset = slot.wrapping_sub(src).min(slot.wrapping_sub(dst));
            if offset < words {
                cells[(dst + offset) as usize] = cells[(src + offset) as usize];
            }
        }
    }
}
