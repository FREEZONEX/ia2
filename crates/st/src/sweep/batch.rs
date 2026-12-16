//! Bounded groups of independent DINT-indexed iterations. The planner
//! proves that each lane can observe only its own array elements and
//! invariant scalars. Only the explicit reductions cross lane boundaries.
//! No scan-time allocation, dynamic compilation or platform-specific instructions.
use super::*;
use crate::{reduction::can_defer_mod, scalar::Calculation};

mod plan;

const WIDTH: usize = 64;
const MIN_LANES: usize = 8;
// Each mask byte is either zero or all ones. This lets us mask a
// skipped instruction count directly and sign-extend the same byte
// when selecting a 32-bit word.
type Mask = [u8; WIDTH];
const STEPS: usize = 80;
const _: () = assert!(STEPS <= u8::MAX as usize);
const SLOTS: usize = 48;
type Vector = [u32; WIDTH];
type Frame = [Vector; SLOTS];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Column {
    first: Reg,
    bounds: Bounds,
}

impl Column {
    fn position(self, index: i64) -> usize {
        self.first as usize + (index - self.bounds.low) as usize
    }
}

#[derive(Debug, Clone, Copy)]
struct Jump {
    target: usize,
    // The first edge always replaces the saved mask, even with
    // zero active lanes. The rest merge into this group's value.
    first: bool,
    skipped: u8,
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Join(usize),
    Jump(Jump),
    Branch(usize, bool, Jump),
    Test(Binary, Scalar, usize, usize, bool, Jump),
    Binary(usize, Calculation, usize, usize),
    SumProduct {
        dst: usize,
        add: [usize; 2],
        mul: [usize; 2],
    },
    Count(usize, usize),
    AddSum(usize, usize, usize),
    AddProduct(usize, usize, usize),
    ToReal(usize, usize),
    Select(usize, usize, usize),
    Add(usize, usize),
    Subtract(usize, usize),
}

#[derive(Debug, Clone, Copy)]
enum Fold {
    Count,
    Integer,
    SignedMod(Reg),
    Real(usize),
}

#[derive(Debug, Clone)]
pub(crate) struct Batch {
    pub(super) it: Iteration,
    body: Pc,
    low: i64,
    high: i64,
    steps: Box<[Step]>,
    uniforms: Box<[(Reg, usize)]>,
    loads: Box<[(Column, usize)]>,
    stores: Box<[(Column, usize)]>,
    sums: Box<[(Reg, Fold)]>,
    clear: usize,
    divisors: Box<[Reg]>,
}

// The VM runs one plan at a time. All of its loops share this buffer,
// even when the loop lives in a called function. A VM without batch
// plans needs no frame. The planner proves every live source is defined.
#[repr(align(64))]
pub(crate) struct Scratch {
    frame: Frame,
    incoming: [Mask; STEPS + 1],
}

impl Scratch {
    pub(crate) fn prepare(plans: &[Sweep]) -> Option<Box<Self>> {
        plans.iter().any(|s| matches!(s, Sweep::Batch(_))).then(|| {
            Box::new(Self {
                frame: [[0; WIDTH]; SLOTS],
                incoming: [[0; WIDTH]; STEPS + 1],
            })
        })
    }
}

impl Batch {
    #[inline(never)]
    pub(super) fn enter(
        &self,
        scratch: &mut Scratch,
        cells: &mut [u64],
        log: Option<&mut Changes>,
        pc: &mut Pc,
        meter: &mut impl Meter,
    ) -> Result<bool, Trap> {
        let Some(visits) = Visits::begin(self.it, cells, pc, self.body)? else {
            return Ok(true);
        };
        if visits.count < MIN_LANES
            || visits.low() < self.low
            || visits.high() > self.high
            || self.divisors.iter().any(|&r| cells[r as usize] as i32 == 0)
        {
            return Ok(true);
        }
        let completed = if visits.step == 1 {
            self.groups::<true>(scratch, cells, &visits, meter)
        } else {
            self.groups::<false>(scratch, cells, &visits, meter)
        }?;
        if !completed {
            return Ok(false);
        }
        if let Some(log) = log {
            for &(col, _) in &self.stores {
                visits.record(log, col.position(visits.low()));
            }
        }
        cells[visits.counter] = visits.next;
        *pc += self.body + 1;
        Ok(true)
    }

    // Keep the contiguous case visible to the vectorizer. Other steps
    // gather and scatter just the selected elements, in loop order.
    #[inline(never)]
    fn groups<const CONTIGUOUS: bool>(
        &self,
        scratch: &mut Scratch,
        cells: &mut [u64],
        visits: &Visits,
        meter: &mut impl Meter,
    ) -> Result<bool, Trap> {
        let step = if CONTIGUOUS { 1 } else { visits.step };
        let Scratch { frame, incoming } = scratch;
        for &(reg, slot) in &self.uniforms {
            frame[slot] = [cells[reg as usize] as u32; WIDTH];
        }
        for offset in (0..visits.count).step_by(WIDTH) {
            let index = visits.first + offset as i64 * step;
            let n = (visits.count - offset).min(WIDTH);
            // Counts overwrite their slot. REAL folds read their own
            // source. Only per-lane accumulators need an initial zero.
            frame[..self.clear].fill([0; WIDTH]);
            frame[self.sums.len()] = std::array::from_fn(|i| {
                (index as u32).wrapping_add((i as u32).wrapping_mul(step as u32))
            });
            for &(col, slot) in &self.loads {
                let at = col.position(index);
                let dst = &mut frame[slot];
                if CONTIGUOUS {
                    let read = |dst: &mut Vector, src: &[u64]| {
                        for (word, &cell) in dst.iter_mut().zip(src) {
                            *word = cell as u32;
                        }
                    };
                    if n == WIDTH {
                        read(dst, &cells[at..at + WIDTH]);
                    } else {
                        read(dst, &cells[at..at + n]);
                    }
                } else {
                    for (i, word) in dst[..n].iter_mut().enumerate() {
                        *word = cells[(at as i64 + i as i64 * step) as usize] as u32;
                    }
                }
            }
            // Speculation is confined to this frame. Account for exactly
            // the scalar paths taken before publishing any part of a group.
            if !meter.allow_more(self.evaluate(frame, incoming, n)?) {
                return Ok(false);
            }
            // Reductions are independent. Work back from the last
            // declared sum without reordering its terms.
            for (&(reg, fold), delta) in self.sums.iter().zip(frame.iter()).rev() {
                let initial = cells[reg as usize];
                cells[reg as usize] = match fold {
                    Fold::Count => (initial as u32).wrapping_add(delta[0]) as i32 as u64,
                    Fold::Integer => delta
                        .iter()
                        .copied()
                        .fold(initial as u32, u32::wrapping_add)
                        as i32 as u64,
                    // Inactive lanes contribute zero. Repeating MOD on
                    // a remainder leaves the last live result unchanged.
                    Fold::SignedMod(r) => {
                        modular_sum(initial as i32, delta, cells[r as usize] as i32) as u64
                    }
                    // Round each REAL addition in order. Since NaN plus
                    // anything stays NaN, encode once at the visible store.
                    Fold::Real(slot) => {
                        let start = f32::from_bits(initial as u32);
                        let add = |a, &x| a + f32::from_bits(x);
                        let sum = if n == WIDTH {
                            frame[slot].iter().fold(start, add)
                        } else {
                            frame[slot][..n].iter().fold(start, add)
                        };
                        crate::scalar::real_bits(sum)
                    }
                };
            }
            for &(col, slot) in &self.stores {
                let at = col.position(index);
                let signed = col.bounds.element == Some(Scalar::Dint);
                let encode = |word: u32| {
                    if signed {
                        word as i32 as u64
                    } else {
                        word as u64
                    }
                };
                let values = &frame[slot];
                if CONTIGUOUS {
                    let write = |dst: &mut [u64]| {
                        for (cell, &word) in dst.iter_mut().zip(values) {
                            *cell = encode(word);
                        }
                    };
                    if n == WIDTH {
                        write(&mut cells[at..at + WIDTH]);
                    } else {
                        write(&mut cells[at..at + n]);
                    }
                } else {
                    for (i, &word) in values[..n].iter().enumerate() {
                        cells[(at as i64 + i as i64 * step) as usize] = encode(word);
                    }
                }
            }
        }
        Ok(true)
    }

    fn evaluate(
        &self,
        frame: &mut Frame,
        incoming: &mut [Mask; STEPS + 1],
        n: usize,
    ) -> Result<u64, Trap> {
        // Only live lanes can branch, add to a reduction or spend budget.
        // Any spare words at the end of a column stay private to this frame.
        let mut active = mask(|i| i < n);
        let mut skipped = [0u8; WIDTH];

        let work = u64::from(self.body + 2) * n as u64;
        for &step in &self.steps {
            // A taken branch pays for its own instruction. Only the open
            // interval between the branch and its target is skipped.
            // Edges only go forward, so a lane cannot skip any of the
            // STEPS instructions twice. Its count fits in one byte.
            let mut branch = |jump: Jump, mask: Mask| {
                let dest = &mut incoming[jump.target];
                for i in 0..WIDTH {
                    let taken = active[i] & mask[i];
                    dest[i] = if jump.first { taken } else { dest[i] | taken };
                    active[i] ^= taken;
                    skipped[i] += taken & jump.skipped;
                }
            };
            match step {
                Step::Join(target) => {
                    for i in 0..WIDTH {
                        active[i] |= incoming[target][i];
                    }
                }
                Step::Jump(jump) => branch(jump, [u8::MAX; WIDTH]),
                Step::Branch(arg, when, jump) => {
                    let data = &frame[arg];
                    branch(jump, mask(|i| (data[i] != 0) == when));
                }
                Step::Test(op, ty, a, b, when, jump) => {
                    branch(jump, compare(op, ty, &frame[a], &frame[b], when)?);
                }
                Step::Select(d, input, old) => {
                    // Select values from two complete vectors. Selecting
                    // between pointers can force a scalar load per lane.
                    let (new, old) = (frame[input], frame[old]);
                    for (i, word) in frame[d].iter_mut().enumerate() {
                        let m = active[i] as i8 as u32;
                        *word = (new[i] & m) | (old[i] & !m);
                    }
                }
                Step::ToReal(d, input) => {
                    frame[d] = std::array::from_fn(|i| (frame[input][i] as i32 as f32).to_bits());
                }
                Step::SumProduct {
                    dst,
                    add: [a, b],
                    mul: [c, d],
                } => {
                    let (src, out) = frame.split_at_mut(dst);
                    let (a, b, c, d) = (&src[a], &src[b], &src[c], &src[d]);
                    out[0] = std::array::from_fn(|i| {
                        a[i].wrapping_add(b[i])
                            .wrapping_add(c[i].wrapping_mul(d[i]))
                    });
                }
                Step::Count(sum, term) => {
                    let count = active.iter().map(|x| u32::from(x & 1)).sum::<u32>();
                    frame[sum][0] = frame[term][0].wrapping_mul(count);
                }
                Step::AddSum(sum, a, b) => {
                    let (a, b) = (frame[a], frame[b]);
                    accumulate(&mut frame[sum], &active, |i| a[i].wrapping_add(b[i]));
                }
                Step::AddProduct(sum, a, b) => {
                    let (a, b) = (frame[a], frame[b]);
                    accumulate(&mut frame[sum], &active, |i| a[i].wrapping_mul(b[i]));
                }
                Step::Add(sum, term) => {
                    let arg = frame[term];
                    accumulate(&mut frame[sum], &active, |i| arg[i]);
                }
                Step::Subtract(sum, term) => {
                    let arg = frame[term];
                    accumulate(&mut frame[sum], &active, |i| arg[i].wrapping_neg());
                }
                Step::Binary(d, op, a, b) => {
                    let (src, dst) = frame.split_at_mut(d);
                    calculate(op, &src[a], &src[b], &mut dst[0])?;
                }
            }
        }
        let skipped: u32 = skipped.into_iter().map(u32::from).sum();
        Ok(work - u64::from(skipped))
    }
}

#[inline(always)]
fn accumulate(dst: &mut Vector, active: &Mask, term: impl Fn(usize) -> u32) {
    for (i, word) in dst.iter_mut().enumerate() {
        *word = word.wrapping_add(term(i) & (active[i] as i8 as u32));
    }
}

#[inline(always)]
fn mask(per: impl Fn(usize) -> bool) -> Mask {
    std::array::from_fn(|i| 0u8.wrapping_sub(u8::from(per(i))))
}

// Dispatch once outside each lane loop. The scalar operators remain
// authoritative for comparisons, NaNs, signed arithmetic and rounding.
#[inline]
fn compare(op: Binary, ty: Scalar, a: &Vector, b: &Vector, when: bool) -> Result<Mask, Trap> {
    macro_rules! test {
        ($op:ident) => {
            if ty == Scalar::Dint {
                mask(|i| {
                    Binary::$op.test(Scalar::Dint, a[i] as i32 as u64, b[i] as i32 as u64) == when
                })
            } else {
                mask(|i| Binary::$op.test(Scalar::Real, a[i] as u64, b[i] as u64) == when)
            }
        };
    }
    Ok(match op {
        Binary::Eq => test!(Eq),
        Binary::Ne => test!(Ne),
        Binary::Lt => test!(Lt),
        Binary::Gt => test!(Gt),
        Binary::Le => test!(Le),
        Binary::Ge => test!(Ge),
        _ => return Err(Trap::InvalidOperation),
    })
}

#[inline]
fn calculate(op: Calculation, a: &Vector, b: &Vector, dst: &mut Vector) -> Result<(), Trap> {
    use Calculation::*;
    macro_rules! map {
        ($op:ident) => {
            for i in 0..WIDTH {
                dst[i] = $op.eval(a[i] as u64, b[i] as u64)? as u32;
            }
        };
    }
    match op {
        AddI32 => map!(AddI32),
        SubI32 => map!(SubI32),
        MulI32 => map!(MulI32),
        AddF32 => map!(AddF32),
        SubF32 => map!(SubF32),
        MulF32 => map!(MulF32),
        ModI32 => {
            let divisor = b[0] as i32; // uniform and nonzero by construction
            let magnitude = divisor.unsigned_abs();
            if magnitude.is_power_of_two() {
                // MOD truncates toward zero even for negative dividends.
                let mask = (magnitude - 1) as i32;
                *dst = std::array::from_fn(|i| {
                    let x = a[i] as i32;
                    let bias = (x >> 31) & mask;
                    (((x + bias) & mask) - bias) as u32
                });
            } else {
                *dst = std::array::from_fn(|i| (a[i] as i32).wrapping_rem(divisor) as u32);
            }
        }
        _ => return Err(Trap::InvalidOperation),
    }
    Ok(())
}

fn modular_sum(initial: i32, terms: &Vector, divisor: i32) -> i32 {
    let m = (divisor as i64).abs();
    let mut total = initial as i64;
    let (mut low, mut high) = (0, 0);
    for &word in terms {
        let x = word as i32;
        total += x as i64;
        low = low.min(x);
        high = high.max(x);
    }
    if can_defer_mod(
        Scalar::Dint,
        initial.into(),
        low.into(),
        high.into(),
        m.into(),
    ) {
        (total % m) as i32
    } else {
        terms.iter().fold(initial, |a, &x| {
            a.wrapping_add(x as i32).wrapping_rem(divisor)
        })
    }
}
