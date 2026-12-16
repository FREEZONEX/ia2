//! Compile a disjoint set of CASE labels once. The largest possible
//! span has 2^64 keys. Table sizes stay proportional to the label count.
use crate::{
    program::{Pc, Reg},
    Diagnostic, Scalar, Span, Trap,
};

type Label = (u64, u64, Pc, Span);

#[derive(Debug)]
pub(crate) enum CaseTable {
    /// All inputs are present. An invalid index has no fallback.
    Indexed(Scalar, Box<[Pc]>),
    Instances {
        first: Reg,
        stride: Reg,
        pcs: Box<[Pc]>,
    },
    Dense {
        first: u64,
        stride: u64,
        pcs: Box<[Pc]>,
        otherwise: Pc,
    },
    Sparse {
        sign: u64,
        ranges: Box<[(u64, u64, Pc)]>,
        otherwise: Pc,
    },
}

// A range includes consecutive integers. Otherwise the greatest common
// divisor of offsets is the widest spacing that represents every label.
// Missing entries on that grid retain the ELSE target.
fn label_stride(first: u64, labels: &[Label]) -> u64 {
    let mut step = 0;
    for &(low, high, _, _) in labels {
        if low != high {
            return 1;
        }
        let mut offset = low - first;
        while offset != 0 {
            (step, offset) = (offset, step % offset);
        }
        if step == 1 {
            break;
        }
    }
    step.max(1)
}

impl CaseTable {
    pub fn build(signed: bool, mut labels: Vec<Label>, otherwise: Pc) -> Result<Self, Diagnostic> {
        // A signed value is sign-extended in its slot. Flip the sign bit
        // to obtain the same ordering for integer and enum comparisons.
        let sign = if signed { 1 << 63 } else { 0 };
        for (low, high, _, _) in &mut labels {
            *low ^= sign;
            *high ^= sign;
        }
        labels.sort_unstable_by_key(|&(low, _, _, at)| (low, at.start));
        let mut last = None;
        for &(lo, hi, _, at) in &labels {
            if hi < lo || last.is_some_and(|end| end >= lo) {
                return Err(Diagnostic::new(
                    at,
                    "P4051",
                    "Inverted or overlapping CASE range",
                ));
            }
            last = Some(hi);
        }
        // At most four 32-bit targets per source label. Even with
        // holes the dense representation is smaller than the ranges.
        let first = labels.first().map_or(0, |l| l.0);
        let distance = last.unwrap_or_default() - first;
        let cap = 4 * labels.len() as u64;
        let stride = if distance < cap {
            1
        } else {
            label_stride(first, &labels)
        };
        let last_slot = distance / stride;
        Ok(if last_slot < cap {
            let mut pcs = vec![otherwise; last_slot as usize + 1];
            let slot = |value| ((value - first) / stride) as usize;
            for (lo, hi, target, _) in labels {
                pcs[slot(lo)..=slot(hi)].fill(target);
            }
            // Subtract in the original representation. Crossing zero
            // in a signed range naturally wraps in unsigned arithmetic.
            Self::Dense {
                first: first ^ sign,
                stride,
                pcs: pcs.into_boxed_slice(),
                otherwise,
            }
        } else {
            let ranges = labels
                .into_iter()
                .map(|(lo, hi, pc, _)| (lo, hi, pc))
                .collect();
            Self::Sparse {
                sign,
                ranges,
                otherwise,
            }
        })
    }

    #[inline]
    pub fn target(&self, bits: u64) -> Result<Pc, Trap> {
        match self {
            Self::Instances { first, stride, pcs } => {
                let offset = Reg::try_from(bits)
                    .ok()
                    .and_then(|p| p.checked_sub(*first))
                    .ok_or(Trap::ArrayBounds)?;
                if !offset.is_multiple_of(*stride) {
                    return Err(Trap::ArrayBounds);
                }
                pcs.get((offset / stride) as usize)
                    .copied()
                    .ok_or(Trap::ArrayBounds)
            }
            Self::Indexed(_, pcs) => {
                // Compare all 64 bits before narrowing to a host index.
                if bits >= pcs.len() as u64 {
                    return Err(Trap::OutOfRange);
                }
                Ok(pcs[bits as usize])
            }
            Self::Dense {
                first,
                stride,
                pcs,
                otherwise,
            } => {
                let offset = bits.wrapping_sub(*first);
                let slot = if *stride == 1 {
                    offset
                } else if offset.is_multiple_of(*stride) {
                    offset / *stride
                } else {
                    return Ok(*otherwise);
                };
                Ok(if slot < pcs.len() as u64 {
                    pcs[slot as usize]
                } else {
                    *otherwise
                })
            }
            Self::Sparse {
                sign,
                ranges,
                otherwise,
            } => {
                let n = bits ^ sign;
                let index = ranges.partition_point(|&(_, hi, _)| hi < n);
                Ok(match ranges.get(index) {
                    Some(&(lo, _, pc)) if lo <= n => pc,
                    _ => *otherwise,
                })
            }
        }
    }
}
