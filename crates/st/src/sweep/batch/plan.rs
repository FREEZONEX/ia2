//! Lower the intact loop, before opcode fusion. A failed proof simply
//! leaves the existing scalar instructions in place.
use super::*;

struct Array {
    column: Column,
    value: Option<usize>,
    written: bool,
}

#[derive(Default)]
struct Planner {
    counter: Reg,
    scratch: usize,
    next: usize,
    temps: Vec<Reg>,
    values: Vec<(Reg, usize)>,
    pointers: Vec<(Reg, usize)>,
    arrays: Vec<Array>,
    uniforms: Vec<(Reg, usize)>,
    loads: Vec<(Column, usize)>,
    sums: Vec<(Reg, Fold)>,
    pending: Option<(Reg, usize)>,
    divisors: Vec<Reg>,
    steps: Vec<Step>,
}

impl Planner {
    // Collect the complete write set before classifying anything as
    // invariant. Each private result has exactly one defining instruction.
    fn inspect(&mut self, it: Iteration, body: &[Op]) -> Option<()> {
        for &op in body {
            let dst = match op {
                Op::Binary(d, ..) if (d as usize) < self.scratch => {
                    if [self.counter, it.step, it.limit].contains(&d) {
                        return None;
                    }
                    if !self.is_sum(d) {
                        self.sums.push((d, Fold::Integer));
                    }
                    continue;
                }
                Op::Offset { dst, .. }
                | Op::Read(dst, _)
                | Op::Binary(dst, ..)
                | Op::Convert(dst, _, Scalar::Dint, Scalar::Real) => dst,
                Op::Write(..) | Op::Jump(_) | Op::BinaryBranch { .. } | Op::Branch { .. } => {
                    continue
                }
                _ => return None,
            };
            if (dst as usize) < self.scratch || self.temps.contains(&dst) {
                return None;
            }
            self.temps.push(dst);
        }
        // The first slots collect per-lane deltas, then the induction
        // variable. Only the planner can allocate an instruction result.
        self.next = self.sums.len() + 1;
        (self.next <= SLOTS).then_some(())
    }

    fn is_sum(&self, r: Reg) -> bool {
        self.sums.iter().any(|&(reg, _)| reg == r)
    }

    fn invariant(&self, r: Reg) -> bool {
        r != self.counter && !self.is_sum(r) && !self.temps.contains(&r)
    }

    fn reserve(&mut self, inputs: &[usize]) -> Option<usize> {
        let slot = self.next;
        // The evaluator splits the frame here. A destination must be
        // strictly after all its sources, including a new uniform input.
        if slot >= SLOTS || inputs.iter().any(|&input| input >= slot) {
            return None;
        }
        self.next += 1;
        Some(slot)
    }

    fn input(&mut self, r: Reg) -> Option<usize> {
        if r == self.counter {
            return Some(self.sums.len());
        }
        if let Some(&(_, slot)) = self
            .values
            .iter()
            .chain(&self.uniforms)
            .find(|&&(reg, _)| reg == r)
        {
            return Some(slot);
        }
        if !self.invariant(r) {
            return None;
        }
        let slot = self.reserve(&[])?;
        self.uniforms.push((r, slot));
        Some(slot)
    }

    fn address(&mut self, dst: Reg, first: Reg, bounds: Bounds) -> Option<()> {
        let width = bounds.high as i128 - bounds.low as i128 + 1;
        if first == 0
            || bounds.stride != 1
            || width < MIN_LANES as i128
            || first as i128 + width > self.scratch as i128
            || !matches!(bounds.element?, Scalar::Bool | Scalar::Dint | Scalar::Real)
        {
            return None;
        }
        let column = Column { first, bounds };
        let mut id = self.arrays.len();
        for (i, row) in self.arrays.iter().enumerate() {
            let old = row.column;
            if old == column {
                id = i;
                break;
            }
            if old.first as usize <= column.position(bounds.high)
                && first as usize <= old.position(old.bounds.high)
            {
                return None;
            }
        }
        if id == self.arrays.len() {
            self.arrays.push(Array {
                column,
                value: None,
                written: false,
            });
        }
        self.pointers.push((dst, id));
        Some(())
    }

    fn array(&self, ptr: Reg) -> Option<usize> {
        self.pointers
            .iter()
            .find(|(reg, _)| *reg == ptr)
            .map(|&(_, id)| id)
    }

    // A read names the current immutable value. A later store creates a
    // new value so an earlier read cannot observe the replacement.
    fn read(&mut self, id: usize) -> Option<usize> {
        if let Some(slot) = self.arrays[id].value {
            return Some(slot);
        }
        let slot = self.reserve(&[])?;
        self.loads.push((self.arrays[id].column, slot));
        self.arrays[id].value = Some(slot);
        Some(slot)
    }

    fn write(&mut self, id: usize, value: usize, full: bool) -> Option<()> {
        let slot = if full {
            value
        } else {
            let old = self.read(id)?;
            let dst = self.reserve(&[value, old])?;
            self.steps.push(Step::Select(dst, value, old));
            dst
        };
        self.arrays[id].written = true;
        self.arrays[id].value = Some(slot);
        Some(())
    }

    fn binary(&mut self, d: Reg, op: Calculation, a: Reg, b: Reg, full: bool) -> Option<()> {
        use Calculation::*;
        if op == ModI32 {
            if !self.invariant(b) {
                return None;
            }
            self.divisors.push(b);
        }
        // A sum may feed only the next addition/subtraction, or one
        // unconditional final MOD. Never admit it as an ordinary source.
        let sum = match self.pending.take() {
            Some((prev, id)) => Some((prev == a).then_some(id)?),
            None => self.sums.iter().position(|&(reg, _)| reg == a),
        };
        if let Some(id) = sum {
            let (cell, Fold::Integer) = self.sums[id] else {
                return None;
            };
            if d != cell {
                if (d as usize) < self.scratch {
                    return None;
                }
                self.pending = Some((d, id));
            }
            match op {
                AddI32 | SubI32 => {
                    let term = self.input(b)?;
                    self.steps.push(if op == AddI32 {
                        Step::Add(id, term)
                    } else {
                        Step::Subtract(id, term)
                    });
                }
                AddF32 if full && d == cell => self.sums[id].1 = Fold::Real(self.input(b)?),
                ModI32 if full && d == cell => self.sums[id].1 = Fold::SignedMod(b),
                _ => return None,
            }
        } else {
            if (d as usize) < self.scratch
                || !matches!(
                    op,
                    AddI32 | SubI32 | MulI32 | ModI32 | AddF32 | SubF32 | MulF32
                )
            {
                return None;
            }
            let left = self.input(a)?;
            let right = self.input(b)?;
            let slot = self.reserve(&[left, right])?;
            self.steps.push(Step::Binary(slot, op, left, right));
            self.values.push((d, slot));
        }
        Some(())
    }

    // Temporaries and checked pointers may not cross a control-flow
    // boundary. Every admitted use is dominated by its definition.
    fn boundary(&mut self) {
        self.values.clear();
        self.pointers.clear();
    }

    fn lower(&mut self, body: &[Op], bounds: &[Bounds], top: Pc) -> Option<()> {
        let mut joins = [false; STEPS + 1];
        let mut covered = 0;
        for (p, &op) in body.iter().enumerate() {
            if self.pending.is_some() && (joins[p] || !matches!(op, Op::Binary(..))) {
                return None;
            }
            if joins[p] {
                self.steps.push(Step::Join(p));
                self.boundary();
            }
            // All edges are forward. Once the furthest jump has joined,
            // every lane participates again.
            let full = p >= covered;
            let mut jump = |target: Pc| {
                let target = target.checked_sub(top)? as usize;
                if target <= p || target > body.len() {
                    return None;
                }
                let first = !joins[target];
                joins[target] = true;
                covered = covered.max(target);
                Some(Jump {
                    target,
                    first,
                    skipped: (target - p - 1) as u8,
                })
            };
            let branch = match op {
                Op::Offset {
                    dst,
                    base: Address::Direct(first),
                    bounds: id,
                    index,
                    ty: Scalar::Dint,
                    load: None,
                } if index == self.counter => {
                    self.address(dst, first, bounds[id as usize])?;
                    continue;
                }
                Op::Read(d, ptr) => {
                    let slot = self.read(self.array(ptr)?)?;
                    self.values.push((d, slot));
                    continue;
                }
                Op::Write(ptr, r) => {
                    let value = self.input(r)?;
                    self.write(self.array(ptr)?, value, full)?;
                    continue;
                }
                Op::Convert(d, a, Scalar::Dint, Scalar::Real) => {
                    let arg = self.input(a)?;
                    let slot = self.reserve(&[arg])?;
                    self.steps.push(Step::ToReal(slot, arg));
                    self.values.push((d, slot));
                    continue;
                }
                Op::Binary(d, op, a, b) => {
                    self.binary(d, op, a, b, full)?;
                    continue;
                }
                Op::Jump(t) => Step::Jump(jump(t)?),
                Op::Branch { cond, when, target } => {
                    Step::Branch(self.input(cond)?, when, jump(target)?)
                }
                Op::BinaryBranch {
                    op,
                    ty,
                    a,
                    b,
                    when,
                    target,
                } if op.comparison() && matches!(ty, Scalar::Real | Scalar::Dint) => {
                    Step::Test(op, ty, self.input(a)?, self.input(b)?, when, jump(target)?)
                }
                _ => return None,
            };
            self.steps.push(branch);
            self.boundary();
        }
        self.pending.is_none().then_some(())
    }

    // Folding changes only vector traffic. The body length and all
    // branch costs still refer to the original scalar instructions.
    fn fuse(&mut self, stores: &[(Column, usize)]) {
        use Calculation::{AddI32, MulI32};
        use Step::*;

        // A read from a column can refer directly to an earlier result.
        // Include stores and REAL folds even though neither emits a step.
        let mut uses = [0u16; SLOTS];
        for &(_, slot) in stores {
            uses[slot] += 1;
        }
        for &(_, fold) in &self.sums {
            if let Fold::Real(slot) = fold {
                uses[slot] += 1;
            }
        }
        for &step in &self.steps {
            match step {
                Test(_, _, a, b, ..) | Select(_, a, b) | Binary(_, _, a, b) => {
                    uses[a] += 1;
                    uses[b] += 1;
                }
                Branch(a, ..) | ToReal(_, a) => uses[a] += 1,
                // Sum slots are never ordinary operands.
                Add(sum, term) | Subtract(sum, term) => {
                    uses[sum] += 1;
                    uses[term] += 1;
                }
                Jump(_) | Join(_) => {}
                // Already fused. This pass works on the original definitions.
                Count(..) | AddSum(..) | AddProduct(..) | SumProduct { .. } => return,
            }
        }

        let (mut input, mut output) = (0, 0);
        while input < self.steps.len() {
            let (consumed, step) = match self.steps[input..] {
                // DINT addition is associative modulo 2^32. Both
                // intermediates must be private to this addition.
                [Binary(x, AddI32, a, b), Binary(y, MulI32, c, d), Binary(dst, AddI32, u, v), ..]
                | [Binary(y, MulI32, c, d), Binary(x, AddI32, a, b), Binary(dst, AddI32, u, v), ..]
                    if uses[x] == 1 && uses[y] == 1 && ((x, y) == (u, v) || (x, y) == (v, u)) =>
                {
                    (
                        3,
                        SumProduct {
                            dst,
                            add: [a, b],
                            mul: [c, d],
                        },
                    )
                }
                [Binary(tmp, MulI32, a, b), Add(sum, term), ..]
                    if uses[tmp] == 1 && tmp == term =>
                {
                    (2, AddProduct(sum, a, b))
                }
                [Add(sum, a), Add(other, b), ..] if sum == other => (2, AddSum(sum, a, b)),
                // One uniform contribution per active lane. Counting is
                // not valid for signed MOD or for a second contribution.
                [Add(sum, term), ..]
                    if uses[sum] == 1
                        && matches!(self.sums[sum].1, Fold::Integer)
                        && self.uniforms.iter().any(|&(_, slot)| slot == term) =>
                {
                    self.sums[sum].1 = Fold::Count;
                    (1, Count(sum, term))
                }
                _ => (1, self.steps[input]),
            };
            self.steps[output] = step;
            input += consumed;
            output += 1;
        }
        self.steps.truncate(output);
    }
}

impl Batch {
    pub(in crate::sweep) fn plan(
        it: Iteration,
        body: &[Op],
        scratch: usize,
        bounds: &[Bounds],
        top: Pc,
    ) -> Option<Self> {
        let Address::Direct(counter) = it.counter else {
            return None;
        };
        if it.ty != Scalar::Dint || !(2..=STEPS).contains(&body.len()) {
            return None;
        }
        let mut plan = Planner {
            counter,
            scratch,
            ..Planner::default()
        };
        plan.inspect(it, body)?;
        plan.lower(body, bounds, top)?;
        // Even a statically bound VAR_IN_OUT can alias an array element.
        // Include all scalars, even those first seen after the array read.
        let scalars = [counter, it.limit, it.step]
            .into_iter()
            .chain(plan.uniforms.iter().map(|u| u.0))
            .chain(plan.sums.iter().map(|s| s.0))
            .chain(plan.divisors.iter().copied());
        for reg in scalars {
            if plan.arrays.iter().any(|a| {
                let col = a.column;
                reg >= col.first && reg as usize <= col.position(col.bounds.high)
            }) {
                return None;
            }
        }
        let low = plan.arrays.iter().map(|a| a.column.bounds.low).max()?;
        let high = plan.arrays.iter().map(|a| a.column.bounds.high).min()?;
        if high as i128 - low as i128 + 1 < MIN_LANES as i128 {
            return None;
        }
        let mut stores = vec![];
        for row in &plan.arrays {
            if row.written {
                stores.push((row.column, row.value?));
            }
        }
        if stores.is_empty() && plan.sums.is_empty() {
            return None;
        }
        plan.fuse(&stores);
        let clear = plan
            .sums
            .iter()
            .rposition(|(_, fold)| matches!(fold, Fold::Integer | Fold::SignedMod(_)))
            .map_or(0, |i| i + 1);
        Some(Self {
            it,
            clear,
            body: body.len() as Pc,
            low,
            high,
            steps: plan.steps.into(),
            uniforms: plan.uniforms.into(),
            loads: plan.loads.into(),
            stores: stores.into(),
            sums: plan.sums.into(),
            divisors: plan.divisors.into(),
        })
    }
}
