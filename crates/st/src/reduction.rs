//! Closed form for an integer reduction with a fixed term or the current
//! FOR counter. Keep the original body and back edge for every other case.
//! Direct operands rule out hidden stores through an alias.
use crate::{
    budget::{Meter, MAX_SCAN_INSTRUCTIONS},
    program::{Address, Iteration, Op, Pc, Reg},
    scalar::{Binary, Calculation, Scalar},
    Trap,
};

/// A live register is always less than the 65,535-cell image limit.
/// Keeping the optional modulus in one word preserves 16-byte opcodes.
const NO_MOD: Reg = Reg::MAX;

/// When every dividend keeps the same sign and cannot overflow, the
/// remainders can be deferred to the end. After the first remainder
/// the partial result is bounded by the magnitude of the divisor.
pub(crate) fn can_defer_mod(ty: Scalar, initial: i128, low: i128, high: i128, m: i128) -> bool {
    let (min, max) = ty.integer_range();
    m > 0
        && ((initial >= 0 && low >= 0 && initial.max(m - 1) + high <= max)
            || (initial <= 0 && high <= 0 && initial.min(1 - m) + low >= min))
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct Sum {
    counter: Reg,
    step: Reg,
    limit: Reg,
    dst: Reg,
    term: Reg,
    modulus: Reg,
    ty: Scalar,
    subtract: bool,
}

impl Sum {
    pub fn step(self) -> (Scalar, Reg) {
        (self.ty, self.step)
    }

    /// Match the complete body. Only an unobservable scratch cell may
    /// disappear between addition and remainder.
    pub fn recognize(it: Iteration, body: &[Op], scratch: usize) -> Option<Self> {
        let Address::Direct(counter) = it.counter else {
            return None;
        };
        let &[Op::Binary(mid, op, a, b), ref rest @ ..] = body else {
            return None;
        };
        let ty = it.ty;
        let (dst, modulus) = match rest {
            [] => (mid, NO_MOD),
            &[Op::Binary(out, rem, tmp, m)]
                if tmp == mid
                    && mid as usize >= scratch
                    && m != mid
                    && m != out
                    && m != counter
                    && rem == Calculation::new(Binary::Mod, ty) =>
            {
                (out, m)
            }
            _ => return None,
        };
        let subtract = op == Calculation::new(Binary::Sub, ty);
        if dst == counter || (!subtract && op != Calculation::new(Binary::Add, ty)) {
            return None;
        }
        let term = if a == dst && b != dst {
            b
        } else if !subtract && b == dst && a != dst {
            a
        } else {
            return None;
        };
        Some(Self {
            counter,
            step: it.step,
            limit: it.limit,
            dst,
            term,
            modulus,
            ty,
            subtract,
        })
    }

    /// PC points to the first body instruction. On a failed proof it
    /// stays there. ForNext then performs the ordinary step and test.
    #[inline(never)]
    pub fn enter(
        self,
        cells: &mut [u64],
        pc: &mut Pc,
        meter: &mut impl Meter,
    ) -> Result<bool, Trap> {
        let read = |r: Reg| self.ty.integer(cells[r as usize]);
        let (first, step, end) = (read(self.counter), read(self.step), read(self.limit));
        if step == 0 {
            return Err(Trap::ZeroStep);
        }
        let body = 1 + u32::from(self.modulus != NO_MOD);
        if (step > 0 && first > end) || (step < 0 && first < end) {
            *pc += body + 1;
            return Ok(true);
        }
        // Only optimize bounded trip counts. All subsequent products
        // then fit in i128 even for ULINT at either endpoint.
        let count = (end - first) / step + 1;
        if !(3..=i128::from(MAX_SCAN_INSTRUCTIONS)).contains(&count) {
            return Ok(true);
        }
        let next = first + count * step;
        if !self.ty.fits(next) {
            return Ok(true);
        }
        let (mut a, mut b) = if self.term == self.counter {
            (first, next - step)
        } else {
            let term = read(self.term);
            (term, term)
        };
        if self.subtract {
            (a, b) = (-a, -b);
        }
        let initial = read(self.dst);
        let mut result = initial + (a + b) * count / 2;
        // Fixed-width wrapping commutes with addition. A second modulus
        // also needs a consistent dividend sign and a proof of no wrap
        // before *each* remainder, including the first.
        if self.modulus != NO_MOD {
            let m = read(self.modulus).abs();
            if !can_defer_mod(self.ty, initial, a.min(b), a.max(b), m) {
                return Ok(true);
            }
            result %= m;
        }
        // The header was charged by dispatch. Each back edge costs
        // two units (increment plus comparison), even the final one.
        if !meter.allow_more(count as u64 * u64::from(body + 2)) {
            return Ok(false);
        }
        cells[self.dst as usize] = self.ty.normalize(result as u64);
        cells[self.counter as usize] = next as u64;
        *pc += body + 1;
        Ok(true)
    }
}
