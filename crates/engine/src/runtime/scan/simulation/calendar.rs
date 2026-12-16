//! Virtual tasks all start at zero and never skip a release. Equal periods
//! therefore share one deadline, even across different task priorities.
use super::{Duration, Instant, Invocation, ProgramUnit};
use std::{cmp::Reverse, collections::BinaryHeap};

type Members = [u64; ia2_st::MAX_INSTANCES.div_ceil(64)];

pub(super) struct Calendar {
    periods: Vec<(Duration, Members)>,
    deadlines: BinaryHeap<Reverse<(Instant, usize)>>,
}

impl Calendar {
    pub fn new(units: &[ProgramUnit], order: &[Invocation], origin: Instant) -> Self {
        let mut groups = indexmap::IndexMap::<Duration, Members>::new();
        for (position, call) in order.iter().enumerate() {
            let members = groups.entry(units[call.unit].interval()).or_default();
            members[position / 64] |= 1 << (position % 64);
        }
        Self {
            deadlines: (0..groups.len())
                .map(|index| Reverse((origin, index)))
                .collect(),
            periods: groups.into_iter().collect(),
        }
    }

    pub fn next(&self) -> Instant {
        let Reverse((due, _)) = self.deadlines.peek().expect("nonempty schedule");
        *due
    }

    /// Take every period due together. Bit positions are positions in
    /// the host's sorted dispatch order. Neither heap order nor a period
    /// grouping can reorder invocations, even at coinciding deadlines.
    pub fn take(&mut self, when: Instant) -> impl Iterator<Item = usize> + use<> {
        let mut ready: Members = Default::default();
        while let Some(mut first) = self.deadlines.peek_mut() {
            let Reverse((due, index)) = *first;
            if due != when {
                break;
            }
            let (period, members) = &self.periods[index];
            for (dst, src) in ready.iter_mut().zip(members) {
                *dst |= src;
            }
            *first = Reverse((due + *period, index));
        }
        ready.into_iter().enumerate().flat_map(|(word, mut bits)| {
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let pos = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(pos)
            })
        })
    }
}
