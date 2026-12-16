//! Lower complete loops over plain scalar elements.
//! Bounds, step and final counter must all check out before the first
//! write. Otherwise the original instructions handle every iteration,
//! preserving the first trap and the precise statement that caused it.
use crate::{
    budget::Meter,
    changes::Changes,
    program::{Address, Bounds, Iteration, Op, Pc, Reg},
    scalar::{Binary, Scalar},
    Trap,
};
use std::ops::Range;
mod batch;
mod transform;
pub(crate) use batch::Scratch;
use transform::Transform;

#[derive(Debug, Clone)]
pub(crate) enum Sweep {
    Linear(Linear),
    Batch(Box<batch::Batch>),
}

impl Sweep {
    pub fn step(&self) -> (Scalar, Reg) {
        let it = match self {
            Self::Linear(row) => row.it,
            Self::Batch(plan) => plan.it,
        };
        (it.ty, it.step)
    }

    pub fn recognize(
        it: Iteration,
        body: &[Op],
        scratch: usize,
        bounds: &[Bounds],
        top: Pc,
    ) -> Option<Self> {
        if let Some(row) = Linear::recognize(it, body, scratch, bounds) {
            return Some(Self::Linear(row));
        }
        let plan = batch::Batch::plan(it, body, scratch, bounds, top)?;
        Some(Self::Batch(Box::new(plan)))
    }

    pub fn enter(
        &self,
        scratch: Option<&mut Scratch>,
        cells: &mut [u64],
        bounds: &[Bounds],
        log: Option<&mut Changes>,
        pc: &mut Pc,
        meter: &mut impl Meter,
    ) -> Result<bool, Trap> {
        match self {
            Self::Linear(row) => row.enter(cells, bounds, log, pc, meter),
            Self::Batch(plan) => plan.enter(
                scratch.ok_or(Trap::InvalidOperation)?,
                cells,
                log,
                pc,
                meter,
            ),
        }
    }
}

/// A nonempty arithmetic progression over a single row. The limit may
/// fall between two visits. Check the actual last index, then the terminal
/// increment, before touching any destination or charging a bulk operation.
struct Visits {
    counter: usize,
    first: i64,
    last: i64,
    step: i64,
    count: usize,
    next: u64,
}

impl Visits {
    // The VM has already advanced to the first scalar instruction. On
    // fallback leave it there. Only an empty loop skips the body here.
    #[inline]
    fn begin(it: Iteration, cells: &[u64], pc: &mut Pc, body: Pc) -> Result<Option<Self>, Trap> {
        let step = it.ty.integer(cells[it.step as usize]);
        if step == 0 {
            return Err(Trap::ZeroStep);
        }
        let counter = it.counter.resolve(cells);
        let first = it.ty.integer(cells[counter]);
        let limit = cells[it.limit as usize];
        if !it.contains(first, step, limit) {
            *pc += body + 1;
            return Ok(None);
        }
        let distance = it.ty.integer(limit) - first;
        // A row fits in one register address space. Fall back for
        // wider jumps, unrepresentable bounds or a possible overflow.
        if step.unsigned_abs() > Reg::MAX as u128 {
            return Ok(None);
        }
        let hops = match step {
            1 => distance,
            -1 => -distance,
            _ => distance / step,
        };
        if hops >= Reg::MAX as i128 {
            return Ok(None);
        }
        let last = first + step * hops;
        let next = last + step;
        if !it.ty.fits(next) || first.max(last) > i128::from(i64::MAX) {
            return Ok(None);
        }
        Ok(Some(Self {
            counter,
            first: first as i64,
            last: last as i64,
            step: step as i64,
            count: hops as usize + 1,
            next: next as u64,
        }))
    }

    fn low(&self) -> i64 {
        self.first.min(self.last)
    }

    fn high(&self) -> i64 {
        self.first.max(self.last)
    }

    fn stride(&self) -> usize {
        self.step.unsigned_abs() as usize
    }

    fn record(&self, log: &mut Changes, start: usize) {
        log.record_range(start, self.count, self.stride());
    }
}

#[derive(Debug, Copy, Clone)]
struct Row {
    first: Reg,
    bounds: Reg,
}

impl Row {
    fn region(self, bounds: &[Bounds], low: i64, high: i64) -> Option<Range<usize>> {
        let b = bounds[self.bounds as usize];
        if low < b.low || high > b.high {
            return None;
        }
        let start = self.first as usize + (low - b.low) as usize;
        Some(start..start + (high - low + 1) as usize)
    }
}

#[derive(Debug, Copy, Clone)]
enum Action<Source> {
    Fill(Reg),
    Map(Source, Transform),
    Total {
        dst: Reg,
        ty: Scalar,
        subtract: bool,
    },
}

#[derive(Debug, Copy, Clone)]
pub(crate) struct Linear {
    it: Iteration,
    row: Row,
    action: Action<Row>,
    body: Pc,
}

impl Linear {
    pub fn recognize(
        it: Iteration,
        body: &[Op],
        scratch: usize,
        bounds: &[Bounds],
    ) -> Option<Self> {
        let Address::Direct(counter) = it.counter else {
            return None;
        };
        // Each address must be derived from a direct address and
        // this exact counter. The index and any scalar result must live
        // outside the region, even for statically bound VAR_IN_OUT pins.
        let index = |op: Op| {
            let Op::Offset {
                dst,
                base: Address::Direct(first),
                index,
                bounds: id,
                ty,
                load: None,
            } = op
            else {
                return None;
            };
            let b = bounds[id as usize];
            if (dst as usize) < scratch || index != counter || ty != it.ty || b.stride != 1 {
                return None;
            }
            let row = Row { first, bounds: id };
            let all = row.region(bounds, b.low, b.high)?;
            if first == 0 || all.end > scratch || all.contains(&(counter as usize)) {
                return None;
            }
            Some((row, dst, all))
        };
        let (row, ptr, region) = index(*body.first()?)?;
        let action = match body[1..] {
            [Op::Write(p, value)] if p == ptr && value != ptr => Action::Fill(value),
            [src, Op::Read(tmp, p), ref ops @ .., Op::Write(d, v)]
                if d == ptr && tmp as usize >= scratch =>
            {
                let (source, address, other) = index(src)?;
                let in_place = region == other
                    && bounds[row.bounds as usize] == bounds[source.bounds as usize];
                if p != address
                    || (!in_place && region.start < other.end && other.start < region.end)
                {
                    return None;
                }
                let invariant = |slot: Reg| slot != counter && !region.contains(&(slot as usize));
                let transform = Transform::recognize(ops, tmp, v, scratch, invariant)?;
                Action::Map(source, transform)
            }
            [Op::Read(tmp, p), Op::Binary(dst, op, a, b)]
                if p == ptr && tmp as usize >= scratch =>
            {
                let (op, ty) = op.parts();
                if dst == counter
                    || dst as usize >= scratch
                    || region.contains(&(dst as usize))
                    || !ty.is_integer()
                {
                    return None;
                }
                let subtract = op == Binary::Sub;
                if (!subtract && op != Binary::Add)
                    || !(a == dst && b == tmp || !subtract && b == dst && a == tmp)
                {
                    return None;
                }
                Action::Total { dst, ty, subtract }
            }
            _ => return None,
        };
        Some(Self {
            it,
            row,
            action,
            body: body.len() as Pc,
        })
    }

    #[inline(never)]
    pub fn enter(
        self,
        cells: &mut [u64],
        bounds: &[Bounds],
        log: Option<&mut Changes>,
        pc: &mut Pc,
        meter: &mut impl Meter,
    ) -> Result<bool, Trap> {
        let Some(visits) = Visits::begin(self.it, cells, pc, self.body)? else {
            return Ok(true);
        };
        let (low, high) = (visits.low(), visits.high());
        let stride = visits.stride();
        let Some(range) = self.row.region(bounds, low, high) else {
            return Ok(true);
        };
        // Resolve the second range before charging work. A failed proof
        // falls back at the first body instruction with its budget intact.
        let action = match self.action {
            Action::Map(row, transform) => {
                let Some(src) = row.region(bounds, low, high) else {
                    return Ok(true);
                };
                Action::Map(src, transform)
            }
            Action::Fill(slot) => Action::Fill(slot),
            Action::Total { dst, ty, subtract } => Action::Total { dst, ty, subtract },
        };
        if !meter.allow_more(visits.count as u64 * u64::from(self.body + 2)) {
            return Ok(false);
        }
        match action {
            Action::Fill(slot) if slot as usize == visits.counter => {
                let dst = &mut cells[range.clone()];
                if stride == 1 {
                    for (i, cell) in dst.iter_mut().enumerate() {
                        *cell = (low as u64).wrapping_add(i as u64);
                    }
                } else {
                    for i in (0..dst.len()).step_by(stride) {
                        dst[i] = (low as u64).wrapping_add(i as u64);
                    }
                }
            }
            Action::Fill(slot) => {
                let value = cells[slot as usize];
                let dst = &mut cells[range.clone()];
                if stride == 1 {
                    dst.fill(value);
                } else {
                    for cell in dst.iter_mut().step_by(stride) {
                        *cell = value;
                    }
                }
            }
            Action::Map(src, transform) => transform.apply(cells, src, range.clone(), stride)?,
            Action::Total { dst, ty, subtract } => {
                // Addition modulo 2^width commutes with wrapping at 64
                // bits and narrowing once. Floating point never gets here.
                let values = cells[range.clone()].iter().copied();
                let sum = if stride == 1 {
                    values.fold(0u64, u64::wrapping_add)
                } else {
                    values.step_by(stride).fold(0u64, u64::wrapping_add)
                };
                let acc = &mut cells[dst as usize];
                *acc = ty.normalize(if subtract {
                    acc.wrapping_sub(sum)
                } else {
                    acc.wrapping_add(sum)
                });
            }
        }
        if !matches!(self.action, Action::Total { .. }) {
            if let Some(log) = log {
                visits.record(log, range.start);
            }
        }
        cells[visits.counter] = visits.next;
        *pc += self.body + 1;
        Ok(true)
    }
}
