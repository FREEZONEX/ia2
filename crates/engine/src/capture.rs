//! Snapshot tags and retained leaves each select their own cells. Coalesce
//! only consecutive selections from the same VM into one checked copy.
use ia2_st::{Trap, Vm};

#[derive(Debug, Clone)]
struct Run {
    unit: usize,
    slot: u16,
    start: usize,
    count: usize,
}

#[derive(Default, Debug, Clone)]
pub(crate) struct Capture(Vec<Run>);

impl Capture {
    /// A zero allocation can defer its first write until a timed scan.
    /// Touch each planned range at activation. A complete read replaces
    /// the pattern before publication. Gaps such as text tags stay zero.
    pub fn buffer(&self, len: usize) -> Vec<u64> {
        let mut words = vec![0; len];
        for row in &self.0 {
            words[row.start..row.start + row.count].fill(u64::MAX);
        }
        words
    }

    pub fn push(&mut self, unit: usize, slot: u16, start: usize) {
        if let Some(last) = self.0.last_mut().filter(|last| {
            last.unit == unit
                && last.start + last.count == start
                && last.slot as usize + last.count == slot as usize
        }) {
            last.count += 1;
        } else {
            self.0.push(Run {
                unit,
                slot,
                start,
                count: 1,
            });
        }
    }

    pub fn read(&self, vms: &[Vm], output: &mut [u64]) -> Result<(), Trap> {
        for row in &self.0 {
            vms[row.unit].read_cells(row.slot, &mut output[row.start..row.start + row.count])?;
        }
        Ok(())
    }
}
