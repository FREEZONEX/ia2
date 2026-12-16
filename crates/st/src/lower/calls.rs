use super::*;

/// A checked address and the compile-time layouts it can select.
struct Indexed {
    address: Address,
    array: usize,
}

impl<'a> Compiler<'a> {
    /// Preserve a value across a call that may change its source cell.
    pub(super) fn stable(&mut self, value: Value) -> Result<Value> {
        if value.constant {
            return Ok(value);
        }
        if value.ty.repr().is_none() {
            return self.read_block(value.ty, Address::Direct(value.slot));
        }
        if value.ty.scalar(self.current)?.is_text() {
            let size = self.text[self.bits(value) as usize].max;
            let tmp = self.text_cell(value.ty.scalar(self.current)?, size, vec![], false)?;
            self.emit(Op::TextCopy(tmp.slot, value.slot))?;
            return Ok(tmp);
        }
        let tmp = self.temp(value.ty)?;
        self.emit(Op::Copy(tmp.slot, value.slot))?;
        Ok(tmp)
    }

    pub(super) fn user_function(
        &mut self,
        pou: &'a Pou<'a>,
        name: Name<'a>,
        args: &'a [Argument<'a>],
        scope: &Scope<'a>,
    ) -> Result<Value> {
        if self.folding {
            return Err(constant_error(name.span));
        }
        self.catalog.reference(name.span, pou.name.span);
        let key = name.key();
        let id = if let Some(id) = self.functions.get(&key) {
            *id
        } else {
            let statement = self.current;
            let id = self.routine(pou, false)?;
            self.current = statement;
            self.functions.insert(key, id);
            id
        };
        self.call(id, name, args, scope, None)?;
        let result = self.records[id].result.expect("function has a result");
        self.stable(result)
    }

    pub(super) fn call_block(
        &mut self,
        target: &'a Expr<'a>,
        args: &'a [Argument<'a>],
        scope: &Scope<'a>,
    ) -> Result<()> {
        let ExprKind::Path(text, _) = target.kind else {
            return Err(argument(target.span, "Expected a function block instance"));
        };
        let name = Name {
            text,
            span: target.span,
        };
        let invalid = || {
            Diagnostic::new(
                name.span,
                "P4012",
                format!("'{}' is not a function block instance", name.text),
            )
        };
        if scope.get(&name.key()).is_none() && self.globals.get(&name.key()).is_none() {
            return Err(invalid());
        }
        // Resolve the receiver before any arguments. The address stays
        // fixed even if evaluating an argument changes the source index.
        let place = self.place(target, scope, true)?;
        let Ty::Record(id) = place.binding.value.ty else {
            return Err(invalid());
        };
        if matches!(self.records[id].body, Body::Struct { .. }) {
            return Err(invalid());
        }
        if place.binding.ptr.is_some() && place.block_array.is_none() {
            return Err(unsupported(name.span, "Call a direct array element"));
        }
        let indexed = place.block_array.map(|array| Indexed {
            address: place.binding.address(),
            array,
        });
        self.call(id, name, args, scope, indexed)
    }

    fn call(
        &mut self,
        id: usize,
        name: Name<'a>,
        args: &'a [Argument<'a>],
        scope: &Scope<'a>,
        indexed: Option<Indexed>,
    ) -> Result<()> {
        let at = name.span;
        let body = self.records[id].body;
        let owned = if let Some(i) = &indexed {
            let array = &self.arrays[i.array];
            array.start + 1..array.start + array.words
        } else {
            self.records[id].owned.clone()
        };
        self.catalog
            .work
            .charge(at, self.records[id].fields.len())?;
        let fields = self.records[id].fields.clone();
        let mut seen = HashSet::with_capacity(args.len());
        let mut inputs = Vec::with_capacity(args.len());
        let mut outputs = vec![];
        let mut aliases = vec![];
        let mut positional = 0;
        let mut named = false;
        let last_call = args.iter().rposition(|a| a.value.may_call);
        for (position, arg) in args.iter().enumerate() {
            let here = arg.name.map_or(arg.value.span, |n| n.span);
            let key = if let Some(n) = arg.name {
                named = true;
                n.key()
            } else {
                if named {
                    return Err(argument(
                        here,
                        "Positional arguments must precede named arguments",
                    ));
                }
                let params = &self.records[id].params;
                while positional < params.len()
                    && fields[&params[positional]].section == Section::Output
                {
                    positional += 1;
                }
                let k = *params
                    .get(positional)
                    .ok_or_else(|| argument(here, "Too many inputs"))?;
                positional += 1;
                k
            };
            if !seen.insert(key) {
                return Err(argument(here, format!("Repeated argument '{key}'")));
            }
            let Some(&pin) = fields.get(&key) else {
                return Err(argument(
                    here,
                    format!("Unknown parameter '{key}' of '{}'", name.text),
                ));
            };
            if let (Some(site), Body::User(_)) = (arg.name, body) {
                self.catalog.reference(site.span, pin.at);
            }
            match (pin.section, arg.output) {
                (Section::Input, false) => {
                    let v = self.expr(&arg.value, Some(pin.value.ty), scope)?;
                    let v = self.coerce(v, pin.value.ty, here)?;
                    // Bind all pins in parallel. An indexed text read
                    // holds a buffer handle, possibly to a pin overwritten
                    // by an earlier binding in this same call.
                    let borrowed_text = v.ty.repr().is_some_and(Scalar::is_text)
                        && self.text[self.bits(v) as usize].slot != v.slot;
                    let v = if last_call.is_some_and(|n| n > position)
                        || owned.contains(&v.slot)
                        || (borrowed_text && !inputs.is_empty())
                    {
                        self.stable(v)?
                    } else {
                        v
                    };
                    inputs.push((pin, v));
                }
                (Section::Output, true) => {
                    let dest = self.place(&arg.value, scope, true)?;
                    outputs.push((dest, pin, here));
                }
                (Section::InOut, false) => {
                    let source = self.place(&arg.value, scope, pin.writable)?;
                    let actual = source.binding.value;
                    if !self.compatible_reference(actual.ty, pin.value.ty)
                        || (actual.ty.repr().is_none() && self.words(actual.ty).is_none())
                        || (pin.writable
                            && actual.ty.repr().is_some_and(Scalar::is_text)
                            && self.text[self.bits(pin.value) as usize].max
                                != self.text[self.bits(actual) as usize].max)
                    {
                        return Err(argument(
                            here,
                            "VAR_IN_OUT requires an addressable variable of the exact type and bounds",
                        ));
                    }
                    // Keep the formal access rights across specialization,
                    // including a read-only reference to a mutable variable.
                    aliases.push((
                        key,
                        Binding {
                            value: actual,
                            ptr: source.binding.ptr,
                            ..pin
                        },
                    ));
                }
                _ => {
                    return Err(argument(
                        here,
                        format!("Invalid direction for '{key}'. Inputs use := and outputs use =>"),
                    ))
                }
            }
        }

        for param in &self.records[id].params {
            if fields[param].section == Section::InOut && !seen.contains(param) {
                return Err(argument(at, format!("Missing VAR_IN_OUT '{param}'")));
            }
        }
        if let Body::User(pou) = body {
            if pou.kind == PouKind::Function {
                for v in &pou.variables {
                    if v.section != Section::Input {
                        continue;
                    }
                    let key = v.name.key();
                    if !seen.contains(&key) {
                        if v.init.is_none() {
                            return Err(argument(at, format!("Missing input '{}'", v.name.text)));
                        }
                        self.reset(fields[&key].value)?;
                    }
                }
            }
        }
        for (binding, v) in inputs {
            let dst = self.pin(binding, indexed.as_ref())?;
            self.assign(dst, v, at)?;
        }
        match body {
            Body::Standard(block, base) => {
                let address = match &indexed {
                    Some(i) => self.relative(i.address, 1)?,
                    None => Address::Direct(base),
                };
                self.emit(Op::Standard(block, address))?;
            }
            Body::User(_) => {
                if let Some(i) = &indexed {
                    self.invoke_indexed(i, aliases)?;
                } else {
                    self.invoke(id, aliases, at)?;
                }
            }
            Body::Struct { .. } => return Err(argument(at, "A structure is not callable")),
        }
        for (dst, pin, span) in outputs {
            let src = self.pin(pin, indexed.as_ref())?;
            let value = self.load(src)?;
            self.assign(dst, value, span)?;
        }
        Ok(())
    }

    fn relative(&mut self, address: Address, offset: Reg) -> Result<Address> {
        Ok(match address {
            Address::Direct(base) => Address::Direct(base + offset),
            Address::Indirect(ptr) => Address::Indirect(self.add_offset(ptr, offset)?.slot),
        })
    }

    fn pin(&mut self, binding: Binding, indexed: Option<&Indexed>) -> Result<Place> {
        let mut place = Place::from(binding);
        if let Some(i) = indexed {
            let offset = binding.value.slot - (self.arrays[i.array].start + 1);
            match self.relative(i.address, offset)? {
                Address::Direct(slot) => place.binding.value.slot = slot,
                Address::Indirect(ptr) => place.binding.ptr = Some(ptr),
            }
        }
        Ok(place)
    }

    /// Bind addresses after all arguments have been evaluated. Each formal
    /// has one private address register, shared by its call sites. Recursion
    /// is rejected, so a nested call can never overwrite a live register.
    fn invoke(&mut self, id: usize, mut aliases: Vec<(Key<'a>, Binding)>, at: Span) -> Result<()> {
        for (key, binding) in &mut aliases {
            let Some(ptr) = &mut binding.ptr else {
                continue;
            };
            let formal = self.records[id].fields[key].value.slot;
            let cell = if let Some(&slot) = self.reference_cells.get(&formal) {
                slot
            } else {
                let slot = self.temp(Ty::Scalar(Scalar::Ulint))?.slot;
                self.reference_cells.insert(formal, slot);
                slot
            };
            self.emit(Op::Copy(cell, *ptr))?;
            *ptr = cell;
        }
        let callee = self.enqueue(id, aliases)?;
        self.emit_at(at, Op::Call(callee))?;
        Ok(())
    }

    /// Only the call varies. Evaluate inputs once before dispatch and
    /// collect outputs once after it. Ordinary call edges keep alias
    /// specialization, recursion checks and stack limits unchanged.
    fn invoke_indexed(&mut self, i: &Indexed, aliases: Vec<(Key<'a>, Binding)>) -> Result<()> {
        let (Address::Indirect(address), Some(array)) =
            (i.address, self.arrays[i.array].blocks.clone())
        else {
            return Err(unsupported(self.current, "Expected an indexed user block"));
        };
        let dispatch = self.emit(Op::Jump(0))?;
        let mut targets = Vec::with_capacity(array.ids.len());
        let mut exits = Vec::with_capacity(array.ids.len());
        for (n, &record) in array.ids.iter().enumerate() {
            self.catalog.work.charge(self.current, aliases.len())?;
            targets.push(self.pc());
            self.invoke(record, aliases.clone(), self.current)?;
            if n + 1 < array.ids.len() {
                exits.push(self.emit(Op::Jump(0))?);
            }
        }
        for exit in exits {
            self.patch(exit);
        }
        self.code[dispatch] = Op::Case(address, self.cases.len() as u32);
        self.cases.push(crate::case::CaseTable::Instances {
            first: array.first,
            stride: array.stride,
            pcs: targets.into_boxed_slice(),
        });
        Ok(())
    }
}
