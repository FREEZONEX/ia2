//! Layout of value types. An aggregate starts with an opaque public
//! symbol slot. Its payload is contiguous. Layout metadata belongs to the
//! declaration and can be reused at another static or indexed address.
//! A whole-value copy preserves each destination text buffer's identity.

use super::*;

impl<'a> Compiler<'a> {
    pub(super) fn layout(&self, ty: Ty) -> Layout {
        match ty {
            Ty::Array(i) => self.arrays[i].layout,
            Ty::Record(i) => match self.records[i].body {
                Body::Struct { layout, .. } => layout,
                _ => Layout::Stateful,
            },
            Ty::Scalar(s) if s.is_text() => Layout::Text,
            _ => Layout::Plain,
        }
    }

    pub(super) fn words(&self, ty: Ty) -> Option<Reg> {
        if self.layout(ty) == Layout::Stateful {
            return None;
        }
        Some(match ty {
            Ty::Array(i) => self.arrays[i].words,
            Ty::Record(i) => self.records[i].owned.len() as Reg,
            _ => 1,
        })
    }

    pub(super) fn same_element(&self, a: &Array, b: &Array) -> bool {
        if !self.same_domain(a.elem, b.elem) {
            return false;
        }
        if a.elem.repr().is_some_and(Scalar::is_text) {
            let capacity = |x: &Array| self.text[self.initial[x.start as usize + 1] as usize].max;
            return capacity(a) == capacity(b);
        }
        true
    }

    fn charge_cells(&mut self, n: usize) -> Result<()> {
        if n > MAX_CELLS - self.initial.len() {
            return Err(Diagnostic::limit(self.current, "65,535 cells per instance"));
        }
        self.catalog.work.charge(self.current, n)?;
        Ok(())
    }

    pub(super) fn compatible_reference(&self, actual: Ty, formal: Ty) -> bool {
        match (actual, formal) {
            (Ty::Array(a), Ty::Array(f)) if self.arrays[f].open => {
                let (a, f) = (&self.arrays[a], &self.arrays[f]);
                a.dims.len() == f.dims.len() && self.same_element(a, f)
            }
            _ => self.same_domain(actual, formal),
        }
    }

    pub(super) fn array_bound(
        &mut self,
        upper: bool,
        array: &'a Expr<'a>,
        dimension: &'a Expr<'a>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        let place = self.place(array, scope, false)?;
        let Ty::Array(id) = place.binding.value.ty else {
            return Err(mismatch(array.span, "Expected an array"));
        };
        let n = self.fold(dimension, None, scope, |c, dim| {
            let ty = dim.ty.scalar(dimension.span)?;
            if !ty.is_integer() || matches!(dim.ty, Ty::Enum(_)) {
                return Err(mismatch(
                    dimension.span,
                    "Array dimension must be a positive integer constant",
                ));
            }
            Ok(ty.integer(c.bits(dim)))
        })?;
        let a = &self.arrays[id];
        if !(1..=a.dims.len() as i128).contains(&n) {
            return Err(mismatch(dimension.span, "Array dimension is out of range"));
        }
        if a.open {
            // Generic body validation has no call-site bounds to fold.
            return self.temp(Ty::Scalar(Scalar::Dint));
        }
        let b = self.bounds[a.dims[n as usize - 1] as usize];
        let limit = if upper { b.high } else { b.low };
        let kind = if i32::try_from(limit).is_ok() {
            Scalar::Dint
        } else {
            Scalar::Lint
        };
        self.literal(kind, limit as u64)
    }

    /// Value elements share a layout. Blocks have distinct state and
    /// qualified paths. Neither layout can grow after linking.
    pub(super) fn array(
        &mut self,
        dims: Coordinates,
        inner: &'a Spec<'a>,
        scope: &Scope<'a>,
        open: bool,
    ) -> Result<Value> {
        let at = inner.name.span;
        let mut value = self.temp(Ty::Array(0))?;
        let mut len = 1usize;
        for &(low, high) in dims.iter() {
            len = usize::try_from(high as i128 - low as i128 + 1)
                .ok()
                .and_then(|n| len.checked_mul(n))
                .filter(|&n| n > 0 && n < MAX_CELLS)
                .ok_or_else(|| Diagnostic::limit(at, "array size"))?;
        }
        let first = self.element(&dims, 0, inner, scope)?;
        let base = first.slot as usize;
        let width = self.initial.len() - base;
        let size = len * width;
        debug_assert_eq!(base, value.slot as usize + 1);
        if size > MAX_CELLS - base {
            return Err(Diagnostic::limit(at, "65,535 cells per instance"));
        }
        let mut stride = width;
        let mut bounds = Vec::with_capacity(dims.len());
        for &(lo, hi) in dims.iter().rev() {
            bounds.push(self.bound(lo, hi, stride as Reg, first.ty.repr())?);
            stride *= (hi as i128 - lo as i128 + 1) as usize;
        }
        bounds.reverse();

        let layout = self.layout(first.ty);
        if open && layout == Layout::Stateful {
            return Err(unsupported(at, "An array of blocks needs fixed bounds"));
        }
        // Built-in blocks have fixed, zero-initialized scalar storage. Their
        // pins can share one layout, even for a statically indexed call.
        let blocks = match first.ty {
            Ty::Record(id) if matches!(self.records[id].body, Body::Standard(..)) => {
                self.charge_cells(size - width)?;
                self.initial.grow(base + size, 0);
                None
            }
            Ty::Record(id) if matches!(self.records[id].body, Body::User(_)) => {
                let mut ids = Vec::with_capacity(len);
                ids.push(id);
                for index in 1..len {
                    let next = self.element(&dims, index, inner, scope)?;
                    let Ty::Record(id) = next.ty else {
                        return Err(mismatch(at, "Inconsistent block array element"));
                    };
                    if self.initial.len() - next.slot as usize != width {
                        return Err(mismatch(at, "Inconsistent block array layout"));
                    }
                    ids.push(id);
                }
                Some(BlockArray {
                    first: first.slot,
                    stride: width as Reg,
                    ids: ids.into(),
                })
            }
            _ if layout != Layout::Stateful => {
                self.charge_cells(size - width)?;
                if layout == Layout::Text {
                    self.initial.grow(base + size, 0);
                    for i in 1..len {
                        self.replicate(base, base + i * width, width, true)?;
                    }
                } else if width == 1 {
                    self.initial.grow(base + size, self.initial[base]);
                } else {
                    while self.initial.len() < base + size {
                        let count =
                            (self.initial.len() - base).min(base + size - self.initial.len());
                        self.initial.dense().extend_from_within(base..base + count);
                    }
                }
                None
            }
            _ => {
                return Err(unsupported(
                    at,
                    "Use copyable values or direct function block elements in an array",
                ))
            }
        };
        value.ty = Ty::Array(self.arrays.len());
        self.arrays.push(Array {
            coordinates: dims,
            open,
            start: value.slot,
            layout,
            words: (size + 1) as Reg,
            elem: first.ty,
            dims: bounds,
            len,
            blocks,
        });
        Ok(value)
    }

    fn element(
        &mut self,
        dims: &Coordinates,
        index: usize,
        inner: &'a Spec<'a>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        self.path.push(PathPart::Element {
            dims: dims.clone(),
            index,
        });
        let element = self.allocate(inner, None, scope);
        self.path.pop();
        element
    }

    /// Initialize the allocated destination in place. Constant-expression
    /// scratch must never become part of a field offset or array stride.
    pub(super) fn initialize(
        &mut self,
        dst: Value,
        init: Option<&'a Expr<'a>>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        let Some(expr) = init else { return Ok(dst) };
        self.catalog.work.charge(expr.span, 1)?;
        match (dst.ty, &expr.kind) {
            (Ty::Record(id), ExprKind::Record(args))
                if matches!(self.records[id].body, Body::Struct { .. }) =>
            {
                let fields = self.records[id].fields.clone();
                let base = self.records[id].owned.start;
                let mut seen = HashSet::new();
                for arg in args {
                    let name = arg.name.ok_or_else(|| constant_error(arg.value.span))?;
                    let key = name.key();
                    if arg.output || !seen.insert(key) {
                        return Err(argument(name.span, "Invalid field initializer"));
                    }
                    let binding = fields.get(&key).ok_or_else(|| unknown(name, &fields))?;
                    self.catalog.reference(name.span, binding.at);
                    let mut field = binding.value;
                    field.slot = dst.slot + (field.slot - base);
                    self.initialize(field, Some(&arg.value), scope)?;
                }
            }
            (Ty::Array(id), ExprKind::List(list)) => {
                let array = &self.arrays[id];
                let (elem, len) = (array.elem, array.len);
                let width = self.words(elem).ok_or_else(|| {
                    unsupported(expr.span, "Initialize block inputs at the call site")
                })? as usize;
                let mut used = 0;
                for &(count, ref expr) in list {
                    if count > len - used {
                        return Err(Diagnostic::new(
                            expr.span,
                            "P4102",
                            "Too many initializers for array",
                        ));
                    }
                    let begin = dst.slot as usize + 1 + used * width;
                    let item = Value {
                        slot: begin as Reg,
                        ty: elem,
                        constant: false,
                    };
                    self.initialize(item, Some(expr), scope)?;
                    self.catalog.work.charge(expr.span, (count - 1) * width)?;
                    if count > 1 && width == 1 && self.layout(elem) != Layout::Text {
                        let bits = self.initial[begin];
                        self.initial.dense()[begin + 1..begin + count].fill(bits);
                    } else {
                        for i in 1..count {
                            if self.layout(elem) == Layout::Text {
                                self.replicate(begin, begin + i * width, width, false)?;
                            } else {
                                self.initial
                                    .dense()
                                    .copy_within(begin..begin + width, begin + i * width);
                            }
                        }
                    }
                    used += count;
                }
            }
            (Ty::Array(_) | Ty::Record(_), _) => return Err(constant_error(expr.span)),
            _ => {
                if dst.ty.scalar(expr.span)?.is_text() {
                    let from = self.fold(expr, Some(dst.ty), scope, |c, v| {
                        Ok(c.text[c.bits(v) as usize].initial.clone())
                    })?;
                    let idx = self.bits(dst) as usize;
                    if from.len() > self.text[idx].max {
                        return Err(Diagnostic::new(
                            expr.span,
                            "P4102",
                            "String initializer exceeds declared length",
                        ));
                    }
                    self.text[idx].initial = from;
                } else {
                    let bits = self.fold(expr, Some(dst.ty), scope, |c, v| Ok(c.bits(v)))?;
                    self.initial[dst.slot as usize] = bits;
                }
            }
        }
        Ok(dst)
    }

    /// Duplicate the template's scalar cells and text contents. During
    /// initialization the destination owns buffers already. New storage
    /// instead appends owners in register order.
    fn replicate(&mut self, src: usize, dst: usize, words: usize, allocate: bool) -> Result<()> {
        self.initial.dense().copy_within(src..src + words, dst);
        let mut i = self.text.partition_point(|t| (t.slot as usize) < src);
        let mut j = if allocate {
            self.text.len()
        } else {
            self.text.partition_point(|t| (t.slot as usize) < dst)
        };
        while i < self.text.len() && (self.text[i].slot as usize) < src + words {
            let t = &self.text[i];
            let owner = dst + (t.slot as usize - src);
            let contents = t.initial.clone();
            if allocate {
                self.put_text(owner as Reg, t.max, contents)?;
            } else {
                debug_assert_eq!(self.text[j].slot as usize, owner);
                self.text[j].initial = contents;
                self.initial[owner] = j as u64;
            }
            i += 1;
            j += 1;
        }
        Ok(())
    }

    pub(super) fn block_op(&self, ty: Ty, dst: Address, src: Option<Address>) -> Result<Op> {
        let words = self.words(ty).ok_or_else(|| {
            unsupported(
                self.current,
                "A function block has identity and cannot be copied or reset as a value",
            )
        })?;
        Ok(match src {
            _ if self.layout(ty) == Layout::Text => Op::TextBlock { dst, src, words },
            Some(source) => Op::copy_block(dst, source, words),
            None => match dst {
                Address::Direct(slot) => Op::ResetBlock(slot, words),
                _ => unreachable!("only declared locals are reset"),
            },
        })
    }

    pub(super) fn read_block(&mut self, ty: Ty, from: Address) -> Result<Value> {
        let out = self.block_temp(ty)?;
        self.emit(self.block_op(ty, Address::Direct(out.slot), Some(from))?)?;
        Ok(out)
    }

    pub(super) fn block_temp(&mut self, ty: Ty) -> Result<Value> {
        let words = self.words(ty).ok_or_else(|| {
            unsupported(
                self.current,
                "An aggregate containing a function block has no bulk copy",
            )
        })? as usize;
        let slot = self.initial.len();
        self.charge_cells(words)?;
        self.initial.grow(slot + words, 0);
        if self.layout(ty) == Layout::Text {
            let template = match ty {
                Ty::Array(i) => self.arrays[i].start,
                Ty::Record(i) => self.records[i].owned.start,
                _ => unreachable!("only aggregates have block temporaries"),
            };
            self.replicate(template as usize, slot, words, true)?;
        }
        Ok(Value {
            slot: slot as Reg,
            ty,
            constant: false,
        })
    }
}
