use crate::{
    budget::{run_scan, Meter, ScanOutcome},
    program::*,
};
use std::sync::atomic::AtomicBool;

/// Traps leave an incomplete scan. The instance becomes terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trap {
    ZeroCallDepth,
    CallDepth,
    InvalidEntry,
    InvalidSlot,
    ReadOnly,
    InvalidOperation,
    DivideByZero,
    OutOfRange,
    ArrayBounds,
    ZeroStep,
    BudgetExceeded,
    Retired,
}

/// A failed integer check. The next FOR value may be wider than a PLC word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeViolation {
    pub value: i128,
    pub low: i128,
    pub high: i128,
}

pub struct Vm<'a> {
    program: &'a Program,
    cells: Vec<u64>,
    changes: Option<Box<crate::changes::Changes>>,
    scratch: Option<Box<crate::sweep::Scratch>>,
    strings: Vec<Vec<u16>>,
    calls: Vec<Pc>,
    pc: Pc,
    terminal: Option<Trap>,
}

impl Program {
    pub fn start(&self) -> Result<Vm<'_>, Trap> {
        if self.max_call_depth == 0 {
            return Err(Trap::ZeroCallDepth);
        }
        let image = &self.image;
        if self.schedule.entries.len() != 1 || image.code.is_empty() {
            return Err(Trap::InvalidEntry);
        }
        let strings = image
            .text
            .iter()
            .map(|spec| {
                let mut s = Vec::with_capacity(spec.max);
                s.extend_from_slice(&spec.initial);
                s
            })
            .collect();
        Ok(Vm {
            program: self,
            cells: image.initial.instantiate(),
            changes: crate::changes::Changes::new(&image.copies),
            scratch: crate::sweep::Scratch::prepare(&image.sweeps),
            strings,
            // The entry counts toward depth but has no return address.
            calls: Vec::with_capacity(usize::from(self.max_call_depth) - 1),
            pc: 0,
            terminal: None,
        })
    }
}

/// A normalized public scalar write bound to one compiled program.
/// Holding the borrow prevents a replaced program from inheriting a
/// previously validated address, even if it reuses a physical slot.
#[derive(Debug, Clone, Copy)]
pub struct CellWrite<'p> {
    program: &'p Program,
    slot: u16,
    bits: u64,
}

impl<'p> Vm<'p> {
    pub fn schedule(&self) -> &Schedule {
        &self.program.schedule
    }
    pub fn location(&self) -> Option<(&str, usize, usize)> {
        self.program.debug.location(self.pc)
    }
    /// Decode only after a terminal interruption. Return addresses point
    /// *past* CALL, so resolve their preceding instruction. No extra
    /// bookkeeping in the interpreter and no read of partial cell values.
    pub fn fault_frames(&self) -> impl Iterator<Item = StackFrame<'_>> {
        std::iter::once(self.pc)
            .chain(self.calls.iter().rev().map(|next| next - 1))
            .take_while(|_| self.terminal.is_some())
            .map_while(|pc| self.program.debug.frame(pc))
    }

    /// Format the inputs of the failed operation, after any promotions.
    /// Only these instructions trap before committing their result. Even
    /// when the destination aliases an input, that input is still intact.
    #[cold]
    pub fn fault_operation(&self) -> Option<String> {
        use crate::scalar::Binary;
        let instruction = *self.program.image.code.get(self.pc as usize)?;
        let operand = |ty: crate::Scalar, slot: Reg| {
            let bits = self.cells[slot as usize];
            // A conversion can fail precisely because its input is not
            // finite. Preserve that evidence even without a valid literal.
            if ty.is_float() && !ty.float(bits).is_finite() {
                Some(format!("{}#{}", ty.name(), ty.render(bits)))
            } else {
                ty.typed_text(bits)
            }
        };
        match (self.terminal?, instruction) {
            (trap, Op::Binary(_, calc, a, b)) => {
                let (op, ty) = calc.parts();
                let symbol = match (trap, op) {
                    (Trap::DivideByZero, Binary::Div) => "/",
                    (Trap::DivideByZero, Binary::Mod) => "MOD",
                    (Trap::DivideByZero | Trap::OutOfRange, Binary::Pow) => "**",
                    _ => return None,
                };
                Some(format!("{} {symbol} {}", operand(ty, a)?, operand(ty, b)?))
            }
            (Trap::OutOfRange, Op::Convert(_, slot, src, dst)) => {
                Some(format!("{} → {}", operand(src, slot)?, dst.name()))
            }
            (Trap::ZeroStep, entry) => {
                let (ty, slot) = match entry {
                    Op::ForBegin(it, _) => (it.ty, it.step),
                    Op::ForSum(sum) => sum.step(),
                    Op::ForSweep(id) => self.program.image.sweeps[id as usize].step(),
                    _ => return None,
                };
                Some(format!("BY {}", operand(ty, slot)?))
            }
            _ => None,
        }
    }

    /// Recover the operand of a trapping check before discarding the VM.
    /// These instructions test the source before mutating it. Never infer
    /// a violation from the PC of a cancelled or budget-limited invocation.
    #[cold]
    pub fn fault_range(&self) -> Option<RangeViolation> {
        let trap = self.terminal?;
        let image = &self.program.image;
        let cells = &self.cells;
        let op = *image.code.get(self.pc as usize)?;
        let range = |id: Reg| {
            let bounds = image.bounds[id as usize];
            (i128::from(bounds.low), i128::from(bounds.high))
        };
        let (value, (low, high)) = match (trap, op) {
            (
                Trap::ArrayBounds,
                Op::Offset {
                    index, ty, bounds, ..
                },
            ) => (ty.integer(cells[index as usize]), range(bounds)),
            (Trap::OutOfRange, Op::CheckRange(slot, ty, bounds)) => {
                (ty.integer(cells[slot as usize]), range(bounds))
            }
            (Trap::OutOfRange, Op::CheckFits(slot, src, dst)) => {
                (src.integer(cells[slot as usize]), dst.integer_range())
            }
            (Trap::OutOfRange, Op::ForNext(it, _)) => {
                let current = it.ty.integer(cells[it.counter.resolve(cells)]);
                let step = it.ty.integer(cells[it.step as usize]);
                (current + step, it.ty.integer_range())
            }
            (Trap::OutOfRange, Op::Case(slot, id)) => {
                let crate::case::CaseTable::Indexed(ty, targets) = &image.cases[id as usize] else {
                    return None;
                };
                (
                    ty.integer(cells[slot as usize]),
                    (0, targets.len() as i128 - 1),
                )
            }
            _ => return None,
        };
        (!(low..=high).contains(&value)).then_some(RangeViolation { value, low, high })
    }

    pub fn call_depth(&self) -> usize {
        1 + self.calls.len()
    }
    pub fn num_variables(&self) -> u16 {
        self.cells.len() as u16
    }
    pub fn read_variable_raw(&self, slot: u16) -> Result<u64, Trap> {
        if self.terminal.is_some() {
            return Err(Trap::Retired);
        }
        self.cells
            .get(slot as usize)
            .copied()
            .ok_or(Trap::InvalidSlot)
    }
    /// Gather a run of adjacent raw slots from a completed invocation.
    /// Debug metadata decides which slots are public. Skip text handles.
    pub fn read_cells(&self, first: u16, out: &mut [u64]) -> Result<(), Trap> {
        if self.terminal.is_some() {
            return Err(Trap::Retired);
        }
        let data = self
            .cells
            .get(first as usize..)
            .and_then(|cells| cells.get(..out.len()))
            .ok_or(Trap::InvalidSlot)?;
        out.copy_from_slice(data);
        Ok(())
    }
    pub fn read_variable(&self, slot: u16) -> Result<i32, Trap> {
        self.read_variable_raw(slot).map(|v| v as i32)
    }
    pub fn write_variable(&mut self, slot: u16, value: i32) -> Result<(), Trap> {
        let bits = self
            .program
            .debug
            .var(slot)
            .ok_or(Trap::InvalidSlot)?
            .encode_write(value)?;
        self.write_variable_raw(slot, bits)
    }
    /// Restore only a declared RETAIN cell. Unlike a debug write this can
    /// target a private FB member, without exposing any other private state.
    pub fn restore_retained(&mut self, slot: u16, bits: u64) -> Result<(), Trap> {
        if self.terminal.is_some() {
            return Err(Trap::Retired);
        }
        let retained = &self.program.debug.retained;
        let index = retained
            .binary_search_by_key(&slot, |v| v.slot)
            .map_err(|_| Trap::InvalidSlot)?;
        let ty = retained[index].scalar.ok_or(Trap::ReadOnly)?;
        let cell = self.cells.get_mut(slot as usize).ok_or(Trap::InvalidSlot)?;
        *cell = ty.retained_bits(bits).ok_or(Trap::OutOfRange)?;
        Ok(())
    }
    pub fn write_variable_raw(&mut self, slot: u16, bits: u64) -> Result<(), Trap> {
        self.apply_write(self.prepare_write(slot, bits)?)
    }

    pub fn prepare_write(&self, slot: u16, bits: u64) -> Result<CellWrite<'p>, Trap> {
        if self.terminal.is_some() {
            return Err(Trap::Retired);
        }
        let symbol = self.program.debug.var(slot).ok_or(Trap::InvalidSlot)?;
        if !symbol.writable {
            return Err(Trap::ReadOnly);
        }
        let ty = symbol.scalar.ok_or(Trap::ReadOnly)?;
        if ty.is_text() {
            return Err(Trap::ReadOnly);
        }
        let bits = ty.civil_bits(ty.normalize(bits) as i64)?;
        if slot as usize >= self.cells.len() {
            return Err(Trap::InvalidSlot);
        }
        Ok(CellWrite {
            program: self.program,
            slot,
            bits,
        })
    }

    #[inline]
    pub fn apply_write(&mut self, write: CellWrite<'_>) -> Result<(), Trap> {
        if self.terminal.is_some() {
            return Err(Trap::Retired);
        }
        if !std::ptr::eq(self.program, write.program) {
            return Err(Trap::InvalidSlot);
        }
        self.cells[write.slot as usize] = write.bits;
        Ok(())
    }
    pub fn string(&self, slot: u16) -> Option<&[u16]> {
        self.read_text(self.program.debug.var(slot)?)
    }
    /// A sampling plan already knows the public symbol index.
    pub fn text_by_index(&self, index: usize) -> Option<&[u16]> {
        self.read_text(self.program.debug.variables.get(index)?)
    }
    fn read_text(&self, symbol: &Symbol) -> Option<&[u16]> {
        if self.terminal.is_some() {
            return None;
        }
        let (id, _) = symbol.text?;
        self.strings.get(id).map(Vec::as_slice)
    }
    /// Standalone clients get the same watchdog as the server and the edge.
    pub fn run_round(&mut self, uptime_us: u64) -> Result<(), Trap> {
        match run_scan(self, uptime_us, &AtomicBool::new(false))? {
            ScanOutcome::Completed => Ok(()),
            _ => Err(Trap::BudgetExceeded),
        }
    }
    pub(crate) fn retire(&mut self, reason: Trap) {
        // A retry must not overwrite the cause of the original interruption.
        if reason != Trap::Retired {
            self.terminal = Some(reason);
        }
    }
    /// A false return means the budget stopped execution before the next op.
    pub(crate) fn execute(&mut self, uptime_us: u64, meter: &mut impl Meter) -> Result<bool, Trap> {
        if self.terminal.is_some() {
            return Err(Trap::Retired);
        }
        if !self.program.schedule.enabled {
            return Ok(true);
        }
        // A partial invocation is unreadable even if an embedder catches a panic.
        self.terminal = Some(Trap::Retired);
        let r = &mut self.cells;
        let image = &self.program.image;
        let code = &image.code;
        let mut pc = 0;
        macro_rules! reg {
            ($i:expr) => {
                r[$i as usize]
            };
        }
        loop {
            self.pc = pc;
            if !meter.allow() {
                return Ok(false);
            }
            let op = code[pc as usize];
            pc += 1;
            match op {
                Op::Copy(d, a) => reg!(d) = reg!(a),
                Op::CopyThree(moves) => {
                    if !meter.allow_block(3) {
                        return Ok(false);
                    }
                    for (d, a) in moves {
                        reg!(d) = reg!(a);
                    }
                    pc += 2;
                }
                Op::CopyBlock {
                    dst,
                    src,
                    words,
                    cost,
                } => {
                    if !meter.allow_block(cost) {
                        return Ok(false);
                    }
                    let offset = |a: Address| a.resolve(r);
                    let (dst, src, len) = (offset(dst), offset(src), words as usize);
                    if src.max(dst) > r.len().saturating_sub(len) || len > r.len() {
                        return Err(Trap::ArrayBounds);
                    }
                    r.copy_within(src..src + len, dst);
                }
                Op::TextBlock { dst, src, words } => {
                    if !meter.allow_block(words) {
                        return Ok(false);
                    }
                    let offset = |a: Address| a.resolve(r);
                    let (to, from) = (offset(dst), src.map(offset));
                    if !transfer(image, r, &mut self.strings, to, from, words as usize, meter)? {
                        return Ok(false);
                    }
                }
                Op::SyncBlock {
                    dst,
                    src,
                    words,
                    cursor,
                } => {
                    if !meter.allow_block(words) {
                        return Ok(false);
                    }
                    self.changes.as_mut().ok_or(Trap::InvalidOperation)?.sync(
                        r,
                        cursor,
                        dst,
                        src,
                        words,
                        &image.copies[cursor as usize].fixed,
                    );
                }
                Op::ResetBlock(start, words) => {
                    if !meter.allow_block(words) {
                        return Ok(false);
                    }
                    let region = start as usize..start as usize + words as usize;
                    image.initial.restore(r, region);
                }
                Op::Reset(d) => reg!(d) = image.initial[d as usize],
                Op::Convert(d, a, src, dst) => reg!(d) = src.convert(reg!(a), dst)?,
                Op::Unary(d, op, ty, a) => reg!(d) = op.eval(ty, reg!(a))?,
                Op::Binary(d, op, a, b) => reg!(d) = op.eval(reg!(a), reg!(b))?,
                Op::Select(d, c, a, b) => reg!(d) = if reg!(c) == 0 { reg!(a) } else { reg!(b) },
                Op::Jump(target) => pc = target,
                Op::Case(slot, id) => pc = image.cases[id as usize].target(reg!(slot))?,
                Op::Branch { cond, when, target } => {
                    if (reg!(cond) != 0) == when {
                        pc = target;
                    }
                }
                Op::BinaryBranch {
                    op,
                    ty,
                    a,
                    b,
                    when,
                    target,
                } => {
                    if (op.eval(ty, reg!(a), reg!(b))? != 0) == when {
                        pc = target;
                    }
                }
                Op::Call(target) => {
                    if self.calls.len() + 1 >= self.program.max_call_depth as usize {
                        return Err(Trap::CallDepth);
                    }
                    self.calls.push(pc);
                    pc = target;
                }
                Op::Return => match self.calls.pop() {
                    Some(next) => pc = next,
                    None => {
                        self.terminal = None;
                        return Ok(true);
                    }
                },
                Op::Standard(block, address) => {
                    let base = address.resolve(r);
                    block.execute(&mut r[base..], uptime_us);
                }
                Op::ForSweep(id) => {
                    if !image.sweeps[id as usize].enter(
                        self.scratch.as_deref_mut(),
                        r,
                        &image.bounds,
                        self.changes.as_deref_mut(),
                        &mut pc,
                        meter,
                    )? {
                        return Ok(false);
                    }
                }
                Op::ForSum(sum) => {
                    if !sum.enter(r, &mut pc, meter)? {
                        return Ok(false);
                    }
                }
                Op::ForBegin(it, exit) => {
                    let stride = it.ty.integer(reg!(it.step));
                    if stride == 0 {
                        return Err(Trap::ZeroStep);
                    }
                    let first = it.ty.integer(r[it.counter.resolve(r)]);
                    if !it.contains(first, stride, reg!(it.limit)) {
                        pc = exit;
                    }
                }
                Op::ForNext(it, top) => {
                    let stride = it.ty.integer(reg!(it.step));
                    let counter = it.counter.resolve(r);
                    let next = it.ty.integer(r[counter]) + stride;
                    if !it.ty.fits(next) {
                        return Err(Trap::OutOfRange);
                    }
                    r[counter] = next as u64;
                    // The back edge includes a second operation, the bounds check.
                    if !meter.allow() {
                        return Ok(false);
                    }
                    if it.contains(next, stride, reg!(it.limit)) {
                        pc = top;
                    }
                }
                Op::CheckFits(a, src, dst) => {
                    if !dst.fits(src.integer(reg!(a))) {
                        return Err(Trap::OutOfRange);
                    }
                }
                Op::CheckRange(a, ty, bounds) => {
                    let b = image.bounds[bounds as usize];
                    let n = ty.integer(reg!(a));
                    if !(b.low as i128..=b.high as i128).contains(&n) {
                        return Err(Trap::OutOfRange);
                    }
                }
                Op::Offset {
                    dst,
                    base,
                    index,
                    bounds,
                    ty,
                    load,
                } => {
                    let b = image.bounds[bounds as usize];
                    let delta = b.offset(ty.integer(reg!(index))).ok_or(Trap::ArrayBounds)?;
                    let addr = base.resolve(r) + usize::from(delta);
                    reg!(dst) = addr as u64;
                    if let Some(out) = load {
                        self.pc = pc;
                        if !meter.allow() {
                            return Ok(false);
                        }
                        reg!(out) = *r.get(addr).ok_or(Trap::ArrayBounds)?;
                        pc += 1;
                    }
                }
                Op::Read(d, ptr) => {
                    reg!(d) = *r.get(reg!(ptr) as usize).ok_or(Trap::ArrayBounds)?
                }
                Op::Write(ptr, a) => {
                    let idx = reg!(ptr) as usize;
                    let val = reg!(a);
                    *r.get_mut(idx).ok_or(Trap::ArrayBounds)? = val;
                    if let Some(log) = &mut self.changes {
                        log.record(idx as Reg);
                    }
                }
                Op::TextCopy(d, a) => {
                    if !copy_text(
                        image,
                        &mut self.strings,
                        reg!(d) as usize,
                        Some(reg!(a) as usize),
                        meter,
                    )? {
                        return Ok(false);
                    }
                }
                Op::TextReset(a) => {
                    if !copy_text(image, &mut self.strings, reg!(a) as usize, None, meter)? {
                        return Ok(false);
                    }
                }
                Op::TextCompare(d, op, a, b) => {
                    let left = &self.strings[reg!(a) as usize];
                    let right = &self.strings[reg!(b) as usize];
                    if !meter.allow_text(left.len().min(right.len())) {
                        return Ok(false);
                    }
                    reg!(d) = op.compare(left, right) as u64;
                }
                Op::TextLen(d, a) => reg!(d) = self.strings[reg!(a) as usize].len() as u64,
                Op::TextFind(d, a, b) => {
                    let text = &self.strings[reg!(a) as usize];
                    let pattern = &self.strings[reg!(b) as usize];
                    if !pattern.is_empty()
                        && pattern.len() <= text.len()
                        && !meter.allow_text(text.len() + pattern.len())
                    {
                        return Ok(false);
                    }
                    reg!(d) = crate::text::find(text, pattern) as u64;
                }
                Op::TextFn(d, kind, args) => {
                    let dst = reg!(d) as usize;
                    if !edit_text(
                        &mut self.strings,
                        dst,
                        image.text[dst].max,
                        kind,
                        args.map(|i| reg!(i)),
                        meter,
                    )? {
                        return Ok(false);
                    }
                }
            }
        }
    }
}

/// Copy only scalar runs between text owners. References can alias
/// themselves, but distinct values of one finite type cannot overlap.
fn transfer(
    image: &Image,
    cells: &mut [u64],
    strings: &mut [Vec<u16>],
    dst: usize,
    src: Option<usize>,
    words: usize,
    meter: &mut impl Meter,
) -> Result<bool, Trap> {
    let range = |base: usize| {
        base.checked_add(words)
            .is_some_and(|end| end <= cells.len())
    };
    if !range(dst) || src.is_some_and(|s| !range(s)) {
        return Err(Trap::ArrayBounds);
    }
    if src == Some(dst) {
        return Ok(true);
    }
    if src.is_some_and(|s| s.abs_diff(dst) < words) {
        return Err(Trap::InvalidOperation);
    }
    let copy = |cells: &mut [u64], start: usize, end: usize| {
        if start == end {
            return;
        }
        if let Some(source) = src {
            cells.copy_within((source + start)..(source + end), dst + start);
        } else {
            let r = dst + start..dst + end;
            image.initial.restore(cells, r);
        }
    };
    let first = image.text.partition_point(|t| (t.slot as usize) < dst);
    let mut start = 0;
    for (i, t) in image.text.iter().enumerate().skip(first) {
        let offset = t.slot as usize - dst;
        if offset >= words {
            break;
        }
        copy(cells, start, offset);
        let source = src.map(|s| cells[s + offset] as usize);
        if !copy_text(image, strings, i, source, meter)? {
            return Ok(false);
        }
        start = offset + 1;
    }
    copy(cells, start, words);
    Ok(true)
}

fn copy_text(
    image: &Image,
    strings: &mut [Vec<u16>],
    dst: usize,
    src: Option<usize>,
    meter: &mut impl Meter,
) -> Result<bool, Trap> {
    let spec = image.text.get(dst).ok_or(Trap::InvalidSlot)?;
    let (target, input): (&mut Vec<u16>, &[u16]) = match src {
        Some(i) if i == dst => return Ok(true),
        Some(i) => {
            let [target, source] = strings
                .get_disjoint_mut([dst, i])
                .map_err(|_| Trap::InvalidSlot)?;
            (target, &source[..spec.max.min(source.len())])
        }
        None => (&mut strings[dst], &spec.initial),
    };
    if !meter.allow_text(input.len()) {
        return Ok(false);
    }
    target.clear();
    target.extend_from_slice(input);
    Ok(true)
}

fn edit_text(
    strings: &mut [Vec<u16>],
    dst: usize,
    max: usize,
    kind: TextFn,
    args: [u64; 4],
    meter: &mut impl Meter,
) -> Result<bool, Trap> {
    let a = args[0] as usize;
    let b = args[1] as usize;
    // An edit produces a fresh temporary. The two input handles can
    // alias each other, including through dynamic VAR_IN_OUT bindings.
    let (target, first, second): (&mut Vec<u16>, &[u16], &[u16]) = if kind.second() && a != b {
        let [target, first, second] = strings
            .get_disjoint_mut([dst, a, b])
            .map_err(|_| Trap::InvalidSlot)?;
        (target, first, second)
    } else {
        let [target, first] = strings
            .get_disjoint_mut([dst, a])
            .map_err(|_| Trap::InvalidSlot)?;
        (target, first, if kind.second() { first } else { &[] })
    };
    let parts = kind.parts(first, second, args)?;
    if !meter.allow_text(parts.len(max)) {
        return Ok(false);
    }
    parts.write(target, max);
    Ok(true)
}
