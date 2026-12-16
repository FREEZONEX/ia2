use super::*;

impl<'a> Compiler<'a> {
    pub(super) fn body(&mut self, pou: &'a Pou<'a>, scope: &Scope<'a>) -> Result<()> {
        self.current = pou.name.span;
        // Reset in declaration order. Function inputs are already bound and
        // FB fields keep their state between calls. A function result is local.
        if pou.kind == PouKind::Function {
            let result = scope[&pou.name.key()].value;
            self.reset(result)?;
        }
        for var in &pou.variables {
            if var.section == Section::Temp
                || (pou.kind == PouKind::Function
                    && matches!(var.section, Section::Local | Section::Output))
            {
                self.reset(scope[&var.name.key()].value)?;
            }
        }
        self.statements(&pou.body, scope)?;
        self.emit(Op::Return)?;
        debug_assert!(self.loops.is_empty());
        Ok(())
    }
    pub(super) fn reset(&mut self, v: Value) -> Result<()> {
        if v.ty.repr().is_none() {
            self.emit(self.block_op(v.ty, Address::Direct(v.slot), None)?)?;
        } else if v.ty.repr().is_some_and(Scalar::is_text) {
            self.emit(Op::TextReset(v.slot))?;
        } else {
            self.emit(Op::Reset(v.slot))?;
        }
        Ok(())
    }
    /// A fresh, single-definition scalar result can go straight to its
    /// destination. Never fold Copy: short-circuit branches can assign the
    /// same cell on more than one path. References and text need their own
    /// store semantics, as do narrowing assignments.
    fn write_direct(&mut self, dest: &Place, value: Value, mark: usize) -> bool {
        let dst = dest.binding.value;
        if dest.binding.ptr.is_some()
            || dst.ty.repr().is_some_and(Scalar::is_text)
            || dst.ty != value.ty
            || value.constant
            || (value.slot as usize) < mark
            || value.slot as usize + 1 != self.initial.len()
        {
            return false;
        }
        let Some(
            Op::Binary(out, ..)
            | Op::Unary(out, ..)
            | Op::Select(out, ..)
            | Op::Convert(out, ..)
            | Op::Read(out, ..)
            | Op::TextLen(out, ..)
            | Op::TextFind(out, ..)
            | Op::TextCompare(out, ..),
        ) = self.code.last_mut()
        else {
            return false;
        };
        if *out != value.slot {
            return false;
        }
        *out = dst.slot;
        self.initial.truncate(self.initial.len() - 1);
        true
    }
    fn branch(&mut self, cond: Value, when: bool, target: Pc, mark: usize) -> Result<usize> {
        // The condition has already been checked as BOOL. When its
        // final operation owns a fresh temporary, branch on that result
        // directly. Eager logical operands still both execute.
        if cond.slot as usize >= mark && cond.slot as usize + 1 == self.initial.len() {
            let fused = match self.code.last().copied() {
                Some(Op::Binary(out, op, a, b)) if out == cond.slot => {
                    let (op, ty) = op.parts();
                    Some(Op::BinaryBranch {
                        op,
                        ty,
                        a,
                        b,
                        when,
                        target,
                    })
                }
                Some(Op::Unary(out, Unary::Not, Scalar::Bool, input)) if out == cond.slot => {
                    Some(Op::Branch {
                        cond: input,
                        when: !when,
                        target,
                    })
                }
                _ => None,
            };
            if let Some(op) = fused {
                let pc = self.code.len() - 1;
                self.code[pc] = op;
                self.initial.truncate(self.initial.len() - 1);
                return Ok(pc);
            }
        }
        self.emit(Op::Branch {
            cond: cond.slot,
            when,
            target,
        })
    }
    fn statements(&mut self, stmts: &'a [Statement<'a>], scope: &Scope<'a>) -> Result<()> {
        use StatementKind::*;
        for stmt in stmts {
            self.current = stmt.span;
            match &stmt.kind {
                Assign(target, rhs) => {
                    let dest = self.place(target, scope, true)?;
                    let mark = self.initial.len();
                    let value = self.expr(rhs, Some(dest.binding.value.ty), scope)?;
                    if !self.write_direct(&dest, value, mark) {
                        self.assign(dest, value, target.span)?;
                    }
                }
                Call(target, args) => self.call_block(target, args, scope)?,
                If(arms, otherwise) => {
                    let mut exits = vec![];
                    for (i, (cond, body)) in arms.iter().enumerate() {
                        self.current = cond.span;
                        let mark = self.initial.len();
                        let test = self.condition(cond, scope)?;
                        let skip = self.branch(test, false, 0, mark)?;
                        self.statements(body, scope)?;
                        if i + 1 != arms.len() || !otherwise.is_empty() {
                            exits.push(self.emit(Op::Jump(0))?);
                        }
                        self.patch(skip);
                    }
                    self.statements(otherwise, scope)?;
                    for at in exits {
                        self.patch(at);
                    }
                }
                Case(selector, arms, otherwise) => self.case(selector, arms, otherwise, scope)?,
                While(cond, body) => {
                    let top = self.pc();
                    let mark = self.initial.len();
                    let test = self.condition(cond, scope)?;
                    let exit = self.branch(test, false, 0, mark)?;
                    self.loop_body(body, scope)?;
                    self.emit(Op::Jump(top))?;
                    self.end_loop();
                    self.patch(exit);
                }
                Repeat(body, cond) => {
                    let top = self.pc();
                    self.loop_body(body, scope)?;
                    self.current = cond.span;
                    let mark = self.initial.len();
                    let test = self.condition(cond, scope)?;
                    self.branch(test, false, top, mark)?;
                    self.end_loop();
                }
                For(f) => self.for_loop(f, scope)?,
                Exit | Continue => {
                    let jump = self.emit(Op::Jump(0))?;
                    let target = self.loops.last_mut().ok_or_else(|| {
                        Diagnostic::new(stmt.span, "P4105", "Expected an enclosing loop")
                    })?;
                    if matches!(stmt.kind, Exit) {
                        target.exits.push(jump);
                    } else {
                        target.continues.push(jump);
                    }
                }
                Return => {
                    self.emit(Op::Return)?;
                }
            }
        }
        Ok(())
    }
    fn loop_body(&mut self, body: &'a [Statement<'a>], scope: &Scope<'a>) -> Result<()> {
        self.loops.push(Loop::default());
        self.statements(body, scope)?;
        let jumps = std::mem::take(&mut self.loops.last_mut().expect("open loop").continues);
        for j in jumps {
            self.patch(j);
        }
        Ok(())
    }
    fn end_loop(&mut self) {
        for j in self.loops.pop().expect("open loop").exits {
            self.patch(j);
        }
    }
    /// Narrowing a dynamic stride can reverse a loop. Validate the
    /// original integer before conversion, just as for constant operands.
    fn loop_operand(&mut self, expr: &'a Expr<'a>, ty: Scalar, scope: &Scope<'a>) -> Result<Value> {
        let value = self.expr(expr, Some(Ty::Scalar(ty)), scope)?;
        let src = value.ty.scalar(expr.span)?;
        if !value.constant && src != ty && src.is_integer() {
            let (low, high) = src.integer_range();
            if !ty.fits(low) || !ty.fits(high) {
                self.emit_at(expr.span, Op::CheckFits(value.slot, src, ty))?;
            }
        }
        self.coerce(value, Ty::Scalar(ty), expr.span)
    }
    fn for_loop(&mut self, f: &'a For<'a>, scope: &Scope<'a>) -> Result<()> {
        let key = f.variable.key();
        let var = *scope
            .get(&key)
            .or_else(|| self.globals.get(&key))
            .ok_or_else(|| unknown(f.variable, scope))?;
        let at = f.variable.span;
        self.catalog.reference(at, var.at);
        let idx = var.value;
        let ty = idx.ty.scalar(at)?;
        if !var.writable || !ty.is_integer() || !matches!(idx.ty, Ty::Scalar(_)) {
            return Err(mismatch(at, "FOR requires a writable integer variable"));
        }
        let start = self.loop_operand(&f.start, ty, scope)?;
        self.assign(var.into(), start, at)?;
        let end = self.loop_operand(&f.end, ty, scope)?;
        let end = self.stable(end)?;
        let step = if let Some(expr) = &f.step {
            let v = self.loop_operand(expr, ty, scope)?;
            self.stable(v)?
        } else {
            self.literal(ty, 1)?
        };
        if step.constant && self.bits(step) == 0 {
            return Err(Diagnostic::new(at, "P4105", "FOR step must be nonzero"));
        }
        let iteration = Iteration {
            counter: var.address(),
            ty,
            step: step.slot,
            limit: end.slot,
        };
        let exit = self.emit(Op::Jump(0))?;
        let top = self.pc();
        let scratch = self.initial.len();
        self.loop_body(&f.body, scope)?;
        let ops = &self.code[top as usize..];
        let entry = if let Some(sum) = crate::reduction::Sum::recognize(iteration, ops, scratch) {
            Op::ForSum(sum)
        } else if let Some(sweep) =
            crate::sweep::Sweep::recognize(iteration, ops, scratch, &self.bounds, top)
        {
            let id = self.sweeps.len() as u32;
            self.sweeps.push(sweep);
            Op::ForSweep(id)
        } else {
            Op::ForBegin(iteration, self.pc() + 1)
        };
        self.current = at;
        self.emit(Op::ForNext(iteration, top))?;
        self.end_loop();
        self.code[exit] = entry;
        Ok(())
    }

    fn case(
        &mut self,
        selector: &'a Expr<'a>,
        arms: &'a [CaseArm<'a>],
        otherwise: &'a [Statement<'a>],
        scope: &Scope<'a>,
    ) -> Result<()> {
        let value = self.expr(selector, None, scope)?;
        let Some(ty) = value.ty.repr().filter(|t| t.is_integer()) else {
            return Err(Diagnostic::new(
                selector.span,
                "P4053",
                "CASE expects an integer or enumeration",
            ));
        };

        let dispatch = self.emit(Op::Jump(0))?;
        let mut labels = Vec::new();
        let mut exits = Vec::with_capacity(arms.len());
        for arm in arms {
            self.catalog.work.charge(selector.span, arm.labels.len())?;
            for (low, high) in &arm.labels {
                let mut label = |e| self.fold(e, Some(value.ty), scope, |c, v| Ok(c.bits(v)));
                let lo = label(low)?;
                let hi = high.as_ref().map(label).transpose()?.unwrap_or(lo);
                labels.push((lo, hi, self.pc(), low.span));
            }
            self.statements(&arm.body, scope)?;
            exits.push(self.emit(Op::Jump(0))?);
        }
        let table = crate::case::CaseTable::build(ty.is_signed(), labels, self.pc())?;
        self.code[dispatch] = Op::Case(value.slot, self.cases.len() as u32);
        self.cases.push(table);
        self.statements(otherwise, scope)?;
        for exit in exits {
            self.patch(exit);
        }
        Ok(())
    }
}
