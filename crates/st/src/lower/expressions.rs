use super::*;
use Scalar::*;

impl<'a> Compiler<'a> {
    fn variant(
        &mut self,
        tag: Option<&str>,
        label: &str,
        hint: Option<Ty>,
        at: Span,
    ) -> Result<Option<Value>> {
        let expected = match hint {
            Some(Ty::Enum(id)) => Some(id),
            _ => None,
        };
        self.catalog
            .enums
            .resolve(tag, label, expected, at)?
            .map(|(id, n, declaration)| {
                self.catalog.variant_reference(at, tag, id, declaration)?;
                self.slot(Ty::Enum(id), n as u64, true)
            })
            .transpose()
    }

    /// Derive the address of a member from a checked indirect base.
    /// All static offsets are within the packed parent layout.
    pub(super) fn add_offset(&mut self, ptr: Reg, delta: Reg) -> Result<Value> {
        let amount = self.literal(Ulint, u64::from(delta))?;
        let target = self.temp(Ty::Scalar(Ulint))?;
        self.emit(Op::Binary(
            target.slot,
            Calculation::new(Binary::Add, Ulint),
            ptr,
            amount.slot,
        ))?;
        Ok(target)
    }

    pub(super) fn place(
        &mut self,
        expr: &'a Expr<'a>,
        scope: &Scope<'a>,
        write: bool,
    ) -> Result<Place> {
        let ExprKind::Path(text, parts) = &expr.kind else {
            return Err(Diagnostic::new(expr.span, "P4103", "Expected a variable"));
        };
        let root = Name {
            text,
            span: expr.span,
        };
        let key = root.key();
        let mut binding = *scope
            .get(&key)
            .or_else(|| self.globals.get(&key))
            .ok_or_else(|| unknown(root, scope))?;
        self.catalog.reference(root.span, binding.at);
        let mut ptr = binding.ptr;
        let mut block_array = None;
        let mut iter = parts.iter();
        while let Some(part) = iter.next() {
            match (binding.value.ty, part) {
                (Ty::Record(id), Part::Field(name)) => {
                    let record = &self.records[id];
                    let mut field = *record
                        .fields
                        .get(&name.key())
                        .ok_or_else(|| unknown(*name, &record.fields))?;
                    let public = matches!(record.body, Body::Struct { .. });
                    if !public && !matches!(field.section, Section::Input | Section::Output) {
                        return Err(mismatch(name.span, "Function block state is private"));
                    }
                    if !matches!(record.body, Body::Standard(..)) {
                        self.catalog.reference(name.span, field.at);
                    }
                    let writable = binding.writable
                        && field.writable
                        && (public || field.section == Section::Input);
                    if public || ptr.is_some() || matches!(record.body, Body::Standard(..)) {
                        // A struct includes the symbol slot in its layout.
                        // Block payloads start one cell after that slot.
                        let base = record.owned.start - Reg::from(!public);
                        let delta = field.value.slot - base;
                        field.value.slot = binding.value.slot + delta;
                        if let Some(index) = ptr {
                            ptr = Some(self.add_offset(index, delta)?.slot);
                        }
                    }
                    block_array = None;
                    // Only immutable value aggregates propagate
                    // constancy. Read-only reference pins may name
                    // storage mutated by another argument.
                    if public && binding.value.constant && ptr.is_none() {
                        field.value.constant = true;
                    }
                    binding = Binding { writable, ..field };
                }
                (Ty::Array(id), Part::Index(first)) => {
                    let ty = self.arrays[id].elem;
                    let base = binding.value.slot + 1;
                    // Keep static subscripts in the address itself. Once an
                    // index is dynamic, the checked pointer lives in a cell.
                    let mut offset = match ptr {
                        Some(index) => Address::Indirect(self.add_offset(index, 1)?.slot),
                        None => Address::Direct(base),
                    };
                    for k in 0..self.arrays[id].dims.len() {
                        let idx = if k == 0 {
                            first
                        } else {
                            let Some(Part::Index(i)) = iter.next() else {
                                return Err(mismatch(first.span, "Missing array index"));
                            };
                            i
                        };
                        let bounds = self.arrays[id].dims[k];
                        let index = self.expr(idx, None, scope)?;
                        let scalar = index.ty.scalar(idx.span)?;
                        if !scalar.is_integer() || matches!(index.ty, Ty::Enum(_)) {
                            return Err(mismatch(idx.span, "An array index must be an integer"));
                        }
                        if index.constant && !self.arrays[id].open {
                            let b = self.bounds[bounds as usize];
                            let delta =
                                b.offset(scalar.integer(self.bits(index))).ok_or_else(|| {
                                    Diagnostic::new(
                                        idx.span,
                                        "P4102",
                                        "Array index outside declared bounds",
                                    )
                                })?;
                            if let Address::Direct(start) = offset {
                                offset = Address::Direct(start + delta);
                                continue;
                            }
                        }
                        let dest = self.temp(Ty::Scalar(Ulint))?;
                        self.emit_at(
                            idx.span,
                            Op::Offset {
                                dst: dest.slot,
                                base: offset,
                                index: index.slot,
                                bounds,
                                ty: scalar,
                                load: None,
                            },
                        )?;
                        offset = Address::Indirect(dest.slot);
                    }
                    let slot = match offset {
                        Address::Direct(slot) => slot,
                        Address::Indirect(index) => {
                            ptr = Some(index);
                            base
                        }
                    };
                    let array = &self.arrays[id];
                    let ty = if let (Address::Direct(_), Some(blocks)) = (offset, &array.blocks) {
                        let index = (slot - blocks.first) / blocks.stride;
                        Ty::Record(blocks.ids[index as usize])
                    } else {
                        if array.layout == Layout::Stateful {
                            block_array = Some(id);
                        }
                        ty
                    };
                    binding.value = Value {
                        slot,
                        ty,
                        constant: binding.value.constant && ptr.is_none(),
                    };
                }
                _ => return Err(mismatch(root.span, "Invalid member access or array index")),
            }
        }
        if write && !binding.writable {
            return Err(Diagnostic::new(
                expr.span,
                "P4103",
                format!("'{}' is read-only", root.text),
            ));
        }
        binding.ptr = ptr;
        Ok(Place {
            binding,
            block_array,
        })
    }

    pub(super) fn load(&mut self, place: Place) -> Result<Value> {
        let value = place.binding.value;
        let Some(ptr) = place.binding.ptr else {
            return Ok(value);
        };
        if value.ty.repr().is_none() {
            return self.read_block(value.ty, Address::Indirect(ptr));
        }
        // For text the template handle carries the capacity at compile time.
        // An indirect read selects the real handle at execution time.
        let out = self.slot(value.ty, self.bits(value), false)?;
        self.emit(Op::Read(out.slot, ptr))?;
        Ok(out)
    }

    pub(super) fn expr(
        &mut self,
        e: &'a Expr<'a>,
        hint: Option<Ty>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        let at = e.span;
        match &e.kind {
            ExprKind::Literal(raw) => {
                // Repeated initializers can expand the same large token
                // many times even when they leave only a scalar result.
                self.catalog.work.charge(at, raw.len() / 16)?;
                if !self.catalog.enums.is_empty() {
                    if let Some((tag, label)) = raw.split_once('#') {
                        if let Some(v) = self.variant(Some(tag), label, hint, at)? {
                            return Ok(v);
                        }
                    }
                }
                match literal::parse(at, raw, hint.and_then(Ty::repr))? {
                    Literal::Bits(ty, bits) => self.literal(ty, bits),
                    Literal::Text(ty, text) => self.text_cell(ty, text.len(), text, true),
                }
            }
            ExprKind::Path(root, parts) => {
                if parts.is_empty() && !self.catalog.enums.is_empty() {
                    let key = Key(root);
                    if scope.get(&key).is_none() && self.globals.get(&key).is_none() {
                        if let Some(v) = self.variant(None, root, hint, at)? {
                            return Ok(v);
                        }
                    }
                }
                let place = self.place(e, scope, false)?;
                self.load(place)
            }
            ExprKind::Unary(op, rhs) => {
                if *op == "-" {
                    if let ExprKind::Literal(raw) = rhs.kind {
                        if raw.as_bytes().first().is_some_and(u8::is_ascii_digit)
                            && !raw.contains('#')
                        {
                            if let Literal::Bits(ty, bits) =
                                literal::parse(at, &format!("-{raw}"), hint.and_then(Ty::repr))?
                            {
                                return self.literal(ty, bits);
                            }
                        }
                    }
                }
                let x = self.expr(rhs, hint, scope)?;
                let ty = x.ty.scalar(at)?;
                if op.eq_ignore_ascii_case("NOT") {
                    if ty != Bool && !ty.is_bits() {
                        return Err(mismatch(at, "NOT needs BOOL or a bit string"));
                    }
                    self.unary(Unary::Not, x, at)
                } else if (ty.is_number() || matches!(ty, Time | Ltime))
                    && !matches!(x.ty, Ty::Enum(_))
                {
                    if *op == "+" {
                        Ok(x)
                    } else {
                        self.unary(Unary::Neg, x, at)
                    }
                } else {
                    Err(mismatch(at, "Expected a number or duration"))
                }
            }
            ExprKind::Binary(op, pair) => {
                let (left, right) = &**pair;
                let mut scratch = [0; 24];
                let upper = crate::lex::keyword(op, &mut scratch);
                if upper == "AND_THEN" || upper == "OR_ELSE" {
                    let x = self.condition(left, scope)?;
                    let stop = upper == "OR_ELSE";
                    if x.constant {
                        if (self.bits(x) != 0) != stop {
                            return self.condition(right, scope);
                        }
                        // Check the operand even if it can never run.
                        let lines = self.line_map.len();
                        let skip = self.emit(Op::Jump(0))?;
                        self.condition(right, scope)?;
                        if self.code.len() == skip + 1 {
                            self.code.truncate(skip);
                            self.line_map.truncate(lines);
                        } else {
                            self.patch(skip);
                        }
                        return Ok(x);
                    }
                    let value = self.temp(Ty::Scalar(Bool))?;
                    self.emit(Op::Copy(value.slot, x.slot))?;
                    let branch = self.emit(Op::Branch {
                        cond: value.slot,
                        when: stop,
                        target: 0,
                    })?;
                    let y = self.condition(right, scope)?;
                    self.emit(Op::Copy(value.slot, y.slot))?;
                    self.patch(branch);
                    return Ok(value);
                }
                let op = operator(upper).ok_or_else(|| unsupported(at, "Unknown operator"))?;
                let hint = if op.comparison() { None } else { hint };
                let a = self.expr(left, hint, scope)?;
                // A function in the right operand can mutate the left lvalue
                // through VAR_IN_OUT or a global. Preserve evaluation order.
                let a = if right.may_call { self.stable(a)? } else { a };
                let hint = if op == Binary::Pow { None } else { Some(a.ty) };
                let b = self.expr(right, hint, scope)?;
                self.binary(op, a, b, at)
            }
            ExprKind::Call(text, args) => self.function(Name { text, span: at }, args, hint, scope),
            ExprKind::List(_) | ExprKind::Record(_) => {
                Err(unsupported(at, "Aggregate literal outside a declaration"))
            }
        }
    }

    pub(super) fn condition(&mut self, e: &'a Expr<'a>, scope: &Scope<'a>) -> Result<Value> {
        let x = self.expr(e, Some(Ty::Scalar(Bool)), scope)?;
        if x.ty != Ty::Scalar(Bool) {
            return Err(mismatch(e.span, "Expected a BOOL condition"));
        }
        Ok(x)
    }
    pub(super) fn unary(&mut self, op: Unary, x: Value, at: Span) -> Result<Value> {
        let ty = x.ty.scalar(at)?;
        if x.constant {
            return self.literal(
                ty,
                op.eval(ty, self.bits(x)).map_err(|_| constant_error(at))?,
            );
        }
        let result = self.temp(Ty::Scalar(ty))?;
        self.emit_at(at, Op::Unary(result.slot, op, ty, x.slot))?;
        Ok(result)
    }
    pub(super) fn convert(&mut self, v: Value, to: Scalar, at: Span) -> Result<Value> {
        let src = v.ty.scalar(at)?;
        if src == to {
            return Ok(Value {
                ty: Ty::Scalar(to),
                ..v
            });
        }
        if !src.can_convert(to) {
            return Err(mismatch(
                at,
                format!("Cannot convert {} to {}", src.name(), to.name()),
            ));
        }
        if v.constant {
            return self.literal(
                to,
                src.convert(self.bits(v), to)
                    .map_err(|_| constant_error(at))?,
            );
        }
        let result = self.temp(Ty::Scalar(to))?;
        self.emit_at(at, Op::Convert(result.slot, v.slot, src, to))?;
        Ok(result)
    }

    pub(super) fn coerce(&mut self, v: Value, ty: Ty, at: Span) -> Result<Value> {
        if self.same_domain(ty, v.ty) {
            // Preserve the source layout and its origin. Pin metadata
            // describes the destination even when the domains coincide.
            return Ok(v);
        }
        if matches!(v.ty, Ty::Enum(_)) || matches!(ty, Ty::Enum(_)) {
            return Err(mismatch(at, "Enumeration types must match"));
        }
        let (src, dst) = (v.ty.scalar(at)?, ty.scalar(at)?);
        if src != dst
            && !(src.is_integer() && dst.is_integer()
                || src.is_number() && dst.is_float()
                || src.is_bits() && dst.is_bits())
        {
            return Err(mismatch(
                at,
                format!("Cannot assign {} to {}", src.name(), dst.name()),
            ));
        }
        if v.constant && !dst.is_float() && !dst.fits(src.integer(self.bits(v))) {
            return Err(constant_error(at));
        }
        if let Ty::Range(_, b) = ty {
            // Reject the original value before a narrowing conversion could
            // wrap it back inside the subrange.
            if v.constant {
                let bounds = self.bounds[b as usize];
                let n = src.integer(self.bits(v));
                if !(bounds.low as i128..=bounds.high as i128).contains(&n) {
                    return Err(constant_error(at));
                }
            } else {
                self.emit_at(at, Op::CheckRange(v.slot, src, b))?;
            }
        }
        let converted = self.convert(v, dst, at)?;
        Ok(Value { ty, ..converted })
    }
    pub(super) fn binary(&mut self, op: Binary, a: Value, b: Value, at: Span) -> Result<Value> {
        use Binary::*;
        let (x, y) = (a.ty.scalar(at)?, b.ty.scalar(at)?);
        let cmp = op.comparison();
        let fail = || {
            mismatch(
                at,
                format!("Invalid operands for {op:?}: {} and {}", x.name(), y.name()),
            )
        };
        if (matches!(a.ty, Ty::Enum(_)) || matches!(b.ty, Ty::Enum(_))) && (!cmp || a.ty != b.ty) {
            return Err(mismatch(at, "Comparisons require the same enumeration"));
        }
        if x.is_text() || y.is_text() {
            if !cmp || x != y {
                return Err(fail());
            }
            if a.constant && b.constant {
                let left = &self.text[self.bits(a) as usize].initial;
                let right = &self.text[self.bits(b) as usize].initial;
                self.catalog
                    .work
                    .charge(at, left.len().min(right.len()) / 16)?;
                return self.literal(Bool, op.compare(left, right) as u64);
            }
            let out = self.temp(Ty::Scalar(Bool))?;
            self.emit(Op::TextCompare(out.slot, op, a.slot, b.slot))?;
            return Ok(out);
        }
        // TIME, DATE, TOD and DT share milliseconds. Select the result
        // type before lowering instead of casting either operand.
        match (op, x, y) {
            (Add | Sub, Dt | Tod, Time) => return self.binary_result(op, x, x, a, b, at),
            (Sub, Date | Dt | Tod, _) if x == y => {
                return self.binary_result(op, Time, Time, a, b, at)
            }
            _ => {}
        }
        let shift = matches!(op, Shl | Shr | Rol | Ror);
        let ty = if op == Pow && !(x.is_integer() && y.is_integer()) {
            if !(x.is_number() || x.is_bits()) || !(y.is_number() || y.is_bits()) {
                return Err(fail());
            }
            if (x == Real || y == Real) && x != Lreal && y != Lreal {
                Real
            } else {
                Lreal
            }
        } else if shift {
            if !x.is_bits() || !y.is_integer() {
                return Err(fail());
            }
            x
        } else if x == y {
            x
        } else if x.is_number() && y.is_number() {
            if x == Lreal || y == Lreal {
                Lreal
            } else if x == Real || y == Real {
                Real
            } else if x.is_signed() == y.is_signed() {
                if x.width() >= y.width() {
                    x
                } else {
                    y
                }
            } else if x.width().max(y.width()) < 64 {
                Lint
            } else if b.constant && x.fits(y.integer(self.bits(b))) {
                x
            } else if a.constant && y.fits(x.integer(self.bits(a))) {
                y
            } else {
                return Err(fail());
            }
        } else if x.is_bits() && y.is_bits() {
            if x.width() >= y.width() {
                x
            } else {
                y
            }
        } else if x.is_bits() && y.is_integer() && b.constant && x.fits(y.integer(self.bits(b))) {
            x
        } else if y.is_bits() && x.is_integer() && a.constant && y.fits(x.integer(self.bits(a))) {
            y
        } else {
            return Err(fail());
        };
        if !cmp && !shift {
            let valid = match op {
                And | Or | Xor => ty == Bool || ty.is_bits(),
                Mod => ty.is_integer(),
                Min | Max => ty.is_number() || matches!(ty, Time | Ltime | Date | Tod | Dt),
                Add | Sub => ty.is_number() || matches!(ty, Time | Ltime),
                _ => ty.is_number(),
            };
            if !valid {
                return Err(fail());
            }
        }
        let a = self.convert(a, ty, at)?;
        let b = if shift { b } else { self.convert(b, ty, at)? };
        self.binary_result(op, ty, if cmp { Bool } else { ty }, a, b, at)
    }

    pub(super) fn binary_result(
        &mut self,
        op: Binary,
        ty: Scalar,
        out_ty: Scalar,
        a: Value,
        b: Value,
        at: Span,
    ) -> Result<Value> {
        if a.constant && b.constant {
            let v = op
                .eval(ty, self.bits(a), self.bits(b))
                .map_err(|e| Diagnostic::new(at, "P4102", format!("Constant expression: {e:?}")))?;
            return self.literal(out_ty, v);
        }
        let out = self.temp(Ty::Scalar(out_ty))?;
        self.emit_at(
            at,
            Op::Binary(out.slot, Calculation::new(op, ty), a.slot, b.slot),
        )?;
        Ok(out)
    }

    pub(super) fn assign(&mut self, dest: Place, v: Value, at: Span) -> Result<()> {
        let dst = dest.binding.value;
        if dst.ty.repr().is_none() {
            if !self.same_domain(dst.ty, v.ty) {
                return Err(mismatch(at, "Aggregate types and bounds must match"));
            }
            let to = dest.binding.address();
            self.emit(self.block_op(dst.ty, to, Some(Address::Direct(v.slot)))?)?;
            return Ok(());
        }
        let v = self.coerce(v, dst.ty, at)?;
        if dst.ty.scalar(at)?.is_text() {
            // Always copy text into the selected buffer, never overwrite its handle.
            let buffer = self.load(dest)?;
            self.emit(Op::TextCopy(buffer.slot, v.slot))?;
        } else if let Some(ptr) = dest.binding.ptr {
            self.emit(Op::Write(ptr, v.slot))?;
        } else if dst.slot != v.slot {
            self.emit(Op::Copy(dst.slot, v.slot))?;
        }
        Ok(())
    }
}

pub(super) fn operator(s: &str) -> Option<Binary> {
    use Binary::*;
    Some(match s {
        "+" | "ADD" => Add,
        "-" | "SUB" => Sub,
        "*" | "MUL" => Mul,
        "/" | "DIV" => Div,
        "MOD" => Mod,
        "**" | "EXPT" => Pow,
        "AND" | "&" => And,
        "OR" => Or,
        "XOR" => Xor,
        "SHL" => Shl,
        "SHR" => Shr,
        "ROL" => Rol,
        "ROR" => Ror,
        "=" | "EQ" => Eq,
        "<>" | "NE" => Ne,
        "<" | "LT" => Lt,
        "<=" | "LE" => Le,
        ">" | "GT" => Gt,
        ">=" | "GE" => Ge,
        "MIN" => Min,
        "MAX" => Max,
        _ => return None,
    })
}
