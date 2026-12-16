use super::*;
use Scalar::*;

impl<'a> Compiler<'a> {
    /// An unused type can still contain an invalid element, circular alias
    /// or bad default. Check it with the same allocator as live instances,
    /// discarding temporary storage after each declaration.
    pub(crate) fn validate_types<'f: 'a>(
        catalog: &'a Catalog<'a>,
        files: impl Iterator<Item = &'f File<'f>>,
        only: Option<u32>,
        reports: &mut crate::link::Reports,
    ) -> Result<()> {
        let mut scratch = Self::for_check(catalog)?;
        let scope = Scope::new();
        let mark = (
            scratch.initial.len(),
            scratch.records.len(),
            scratch.text.len(),
            scratch.text_size,
            scratch.arrays.len(),
            scratch.bounds.len(),
            scratch.retained.len(),
        );
        let mut work = 0usize;
        for decl in files
            .filter(|f| only.is_none_or(|id| id == f.id))
            .flat_map(|file| &file.types)
        {
            if !reports.admit(decl.name.span.file) {
                continue;
            }
            scratch.current = decl.name.span;
            if let Err(e) = scratch.allocate(&decl.spec, decl.init.as_ref(), &scope) {
                reports.push(e);
                // A failed expansion may have left nested declarations
                // unfinished. Rebuild only the scratch state after errors.
                scratch = Self::for_check(catalog)?;
                continue;
            }
            work += scratch.initial.len() - mark.0;
            if work > MAX_CODE {
                return Err(Diagnostic::limit(decl.name.span, "type expansion"));
            }
            scratch.initial.truncate(mark.0);
            scratch.records.truncate(mark.1);
            scratch.text.truncate(mark.2);
            scratch.text_size = mark.3;
            scratch.arrays.truncate(mark.4);
            scratch.bounds.truncate(mark.5);
            scratch.retained.truncate(mark.6);
        }
        Ok(())
    }

    pub(super) fn routine(&mut self, pou: &'a Pou<'a>, public: bool) -> Result<usize> {
        let start = self.initial.len() as Reg;
        let count = pou.variables.len() + usize::from(pou.result.is_some());
        self.reserve_fields(pou.name.span, count)?;
        let mut fields = Scope::routine(count);
        let mut params = vec![];
        let result = if let Some(spec) = &pou.result {
            let v = self.allocate(spec, None, &fields)?;
            if v.ty.repr().is_none() && self.words(v.ty).is_none() {
                return Err(unsupported(
                    spec.name.span,
                    "Function result cannot contain function blocks",
                ));
            }
            fields.insert(
                pou.name.key(),
                Binding {
                    ptr: None,
                    at: pou.name.span,
                    section: Section::Local,
                    value: v,
                    writable: true,
                },
            );
            Some(v)
        } else {
            None
        };
        for v in &pou.variables {
            let key = v.name.key();
            if let Some(first) = fields.get(&key) {
                return Err(duplicate(v.name, "P4014", first.at));
            }
            let binding = self.binding(v, &fields, public, Some(pou.kind))?;
            fields.insert(key, binding);
            if matches!(v.section, Section::Input | Section::Output | Section::InOut) {
                params.push(v.name.key());
            }
        }
        let id = self.records.len();
        self.records.push(Record {
            fields: Rc::new(fields),
            params,
            result,
            entry: None,
            body: Body::User(pou),
            owned: start..self.initial.len() as Reg,
        });
        Ok(id)
    }

    pub(super) fn binding(
        &mut self,
        v: &'a Variable<'a>,
        scope: &Scope<'a>,
        public: bool,
        owner: Option<PouKind>,
    ) -> Result<Binding> {
        let at = v.name.span;
        self.current = at;
        let key = v.name.key();
        if v.section == Section::External {
            let external = *self
                .globals
                .get(&key)
                .ok_or_else(|| unknown(v.name, &self.globals))?;
            if v.retain || v.init.is_some() {
                return Err(mismatch(
                    at,
                    "Declare RETAIN and initializers on VAR_GLOBAL",
                ));
            }
            let global = self.catalog.global_types[&key];
            if !self.same_external_type(global, &v.spec, scope)?
                || (v.constant && external.writable)
            {
                return Err(mismatch(at, "VAR_EXTERNAL type does not match VAR_GLOBAL")
                    .related(external.at, "Global declaration"));
            }
            self.catalog.reference(at, external.at);
            return Ok(external);
        }
        if public {
            if let Some(first) = self.globals.get(&key) {
                return Err(duplicate(v.name, "P4014", first.at));
            }
        }
        // Input qualifiers restrict the callee. The caller still supplies
        // a value on each invocation, so reading a pin can never fold to
        // its declared default. Reference parameters have no initial value.
        let parameter = matches!(v.section, Section::Input | Section::InOut);
        if v.section == Section::InOut && v.init.is_some() {
            return Err(mismatch(at, "VAR_IN_OUT cannot have an initializer"));
        }
        if v.section == Section::Output && v.constant {
            return Err(mismatch(at, "VAR_OUTPUT cannot be CONSTANT"));
        }
        if v.constant && !parameter && v.init.is_none() {
            return Err(constant_error(at));
        }
        if v.retain
            && (v.constant
                || matches!(v.section, Section::Temp | Section::InOut)
                || owner == Some(PouKind::Function))
        {
            return Err(mismatch(at, "This declaration cannot be RETAIN"));
        }
        self.path.push(PathPart::Member(v.name.text));
        let mut value = match &v.spec.shape {
            Shape::OpenArray(shape, elem)
                if v.section == Section::InOut
                    && matches!(owner, Some(PouKind::Function | PouKind::FunctionBlock)) =>
            {
                // Only unused-body validation sees this placeholder. Every
                // executable call specializes on a real caller allocation.
                self.array(vec![(0, 0); *shape].into(), elem, scope, true)?
            }
            _ => self.allocate(&v.spec, v.init.as_deref(), scope)?,
        };
        if v.retain {
            self.retain(v, value)?;
        }
        self.path.pop();
        if owner == Some(PouKind::Function)
            && matches!(value.ty,Ty::Record(i) if !matches!(self.records[i].body,Body::Struct { .. }))
        {
            return Err(Diagnostic::new(
                at,
                "P4054",
                "A FUNCTION cannot contain a function block instance",
            ));
        }
        if (owner == Some(PouKind::Function) || v.section == Section::Temp)
            && value.ty.repr().is_none()
            && self.words(value.ty).is_none()
        {
            return Err(unsupported(
                at,
                "Temporary storage cannot contain function blocks",
            ));
        }
        if v.constant && value.ty.repr().is_none() && self.words(value.ty).is_none() {
            return Err(unsupported(at, "Aggregate constant"));
        }
        value.constant = v.constant && !parameter;
        if public && self.executable {
            let scalar = match value.ty {
                Ty::Scalar(s) => Some(s),
                Ty::Range(s, _) => Some(s),
                _ => None,
            };
            let labels = match value.ty {
                Ty::Enum(i) => Some(self.catalog.enums.display(i)),
                _ => None,
            };
            let type_name = scalar
                .map(|s| s.name().into())
                .unwrap_or_else(|| v.type_name().to_ascii_uppercase().into());
            let text = scalar.filter(|s| s.is_text()).map(|_| {
                let id = self.bits(value) as usize;
                (id, self.text[id].max)
            });
            self.variables.push(Symbol {
                name: v.name.text.to_owned(),
                type_name,
                slot: value.slot,
                scalar,
                retain: v.retain,
                writable: !v.constant && matches!(value.ty,Ty::Scalar(s) if !s.is_text()),
                labels,
                text,
            });
        }
        Ok(Binding {
            ptr: None,
            at,
            section: v.section,
            value,
            writable: !v.constant,
        })
    }

    pub(super) fn allocate(
        &mut self,
        spec: &'a Spec<'a>,
        init: Option<&'a Expr<'a>>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        self.allocate_in(spec, init.map(|expr| (expr, scope)), scope)
    }

    // A named type keeps the scope of its declaration. An explicit
    // initializer still sees the constants at the point of use.
    fn allocate_in(
        &mut self,
        spec: &'a Spec<'a>,
        initial: Option<(&'a Expr<'a>, &Scope<'a>)>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        let init = initial.map(|(expr, _)| expr);
        let init_scope = initial.map_or(scope, |(_, scope)| scope);
        let name = spec.name;
        let at = name.span;
        if self.expanding.len() >= MAX_DEPTH {
            return Err(Diagnostic::limit(at, "type nesting"));
        }
        if self.expanding.contains(&at) {
            return Err(recursive(at));
        }
        self.expanding.push(at);
        let key = name.key();
        let value = match &spec.shape {
            Shape::Named => {
                let binding = self.catalog.resolve(name)?;
                if let Some(Definition::Type(decl)) = binding {
                    self.catalog.reference(at, decl.name.span);
                    let global = Scope::new();
                    let default = decl.init.as_ref().map(|expr| (expr, &global));
                    self.allocate_in(&decl.spec, initial.or(default), &global)?
                } else if let Some(std) = Block::named(key.0) {
                    if init.is_some() {
                        return Err(unsupported(at, "Standard block initializer"));
                    }
                    self.standard(std)?
                } else if let Some(pou) = binding.and_then(|d| d.routine(PouKind::FunctionBlock)) {
                    if init.is_some() {
                        return Err(unsupported(at, "Function block initializer"));
                    }
                    self.catalog.reference(at, pou.name.span);
                    let mut v = self.temp(Ty::Record(0))?;
                    let idx = self.routine(pou, false)?;
                    v.ty = Ty::Record(idx);
                    v
                } else {
                    return Err(Diagnostic::new(
                        at,
                        "P2008",
                        format!("Unknown type '{}'", name.text),
                    ));
                }
            }
            Shape::Struct(decls) => {
                let mut v = self.temp(Ty::Record(0))?;
                let mut fields = Scope::new();
                for field in decls {
                    // A struct is a layout, not a POU scope. Sibling
                    // fields cannot shadow constants in its bounds.
                    let b = self.binding(field, scope, false, None)?;
                    if let Some(first) = fields.insert(field.name.key(), b) {
                        return Err(duplicate(field.name, "P4014", first.at));
                    }
                }
                let layout = fields
                    .iter()
                    .map(|(_, b)| self.layout(b.value.ty))
                    .max()
                    .unwrap_or(Layout::Plain);
                v.ty = Ty::Record(self.records.len());
                self.records.push(Record {
                    fields: Rc::new(fields),
                    body: Body::Struct {
                        declaration: at,
                        layout,
                    },
                    owned: v.slot..self.initial.len() as Reg,
                    params: vec![],
                    result: None,
                    entry: None,
                });
                self.initialize(v, init, init_scope)?
            }
            Shape::OpenArray(_, _) => {
                return Err(mismatch(
                    at,
                    "Open arrays require a FUNCTION or FUNCTION_BLOCK VAR_IN_OUT parameter",
                ))
            }
            Shape::Array(dims, inner) => {
                let dims = self.coordinates(dims, scope)?;
                let v = self.array(dims, inner, scope, false)?;
                self.initialize(v, init, init_scope)?
            }
            _ => {
                let ty = match &spec.shape {
                    Shape::Enum(_) => Ty::Enum(self.catalog.enums.id(at)?),
                    Shape::Range(range) => {
                        let (lo, hi) = self.extent(range, scope)?;
                        let base = Scalar::from_name(key.0)
                            .filter(|s| s.is_integer() && s.fits(lo as i128) && s.fits(hi as i128))
                            .ok_or_else(|| mismatch(at, "Invalid subrange for integer type"))?;
                        Ty::Range(base, self.bound(lo, hi, 1, None)?)
                    }
                    Shape::Scalar(s) | Shape::Text(s, _) => Ty::Scalar(*s),
                    _ => unreachable!("aggregate shapes handled above"),
                };
                let scalar = ty.scalar(at)?;
                let v = if scalar.is_text() {
                    let max = if let Shape::Text(_, n) = &spec.shape {
                        let len = self.bound_value(n, scope)?;
                        if !(1..=65535).contains(&len) {
                            return Err(Diagnostic::limit(
                                n.span,
                                "string length must be 1..65535",
                            ));
                        }
                        len as usize
                    } else {
                        80
                    };
                    self.text_cell(scalar, max, vec![], false)?
                } else {
                    let bits = match ty {
                        Ty::Enum(i) => self.catalog.enums.first(i) as u64,
                        Ty::Range(_, b) => self.bounds[b as usize].low as u64,
                        _ => 0,
                    };
                    self.slot(ty, bits, false)?
                };
                self.initialize(v, init, init_scope)?
            }
        };
        self.expanding.pop();
        Ok(value)
    }

    /// Evaluate with the same rules as executable ST. Copy the result
    /// out before reclaiming temporaries, so declarations, CASE labels
    /// and nested array bounds never change the enclosing layout.
    pub(super) fn fold<T>(
        &mut self,
        expr: &'a Expr<'a>,
        expected: Option<Ty>,
        scope: &Scope<'a>,
        read: impl FnOnce(&Self, Value) -> Result<T>,
    ) -> Result<T> {
        let pc = self.pc();
        let mark = (self.initial.len(), self.text.len(), self.text_size);
        // External type comparisons and CASE labels fold expressions too,
        // even with no active allocation. Never enter a user routine to
        // discover that a call is not a constant. Its own signature may
        // depend on this very expression.
        let parent = std::mem::replace(&mut self.folding, true);
        let value = self
            .expr(expr, expected, scope)
            .and_then(|v| match expected {
                Some(ty) => self.coerce(v, ty, expr.span),
                None => Ok(v),
            });
        self.folding = parent;
        let v = value?;
        if !v.constant || pc != self.pc() {
            return Err(constant_error(expr.span));
        }
        let result = read(self, v)?;
        self.initial.truncate(mark.0);
        self.text.truncate(mark.1);
        self.text_size = mark.2;
        Ok(result)
    }

    fn standard(&mut self, block: Block) -> Result<Value> {
        let v = self.temp(Ty::Record(self.records.len()))?;
        let (inputs, outputs, hidden) = block.layout();
        let base = self.initial.len() as Reg;
        let mut fields = Scope::new();
        let mut params = vec![];
        for (pins, section) in [(inputs, Section::Input), (outputs, Section::Output)] {
            for &(name, s) in pins {
                let value = self.temp(Ty::Scalar(s))?;
                fields.insert(
                    Key(name),
                    Binding {
                        ptr: None,
                        at: self.current,
                        value,
                        section,
                        writable: section == Section::Input,
                    },
                );
                params.push(Key(name));
            }
        }
        for _ in 0..hidden {
            self.temp(Ty::Scalar(Ulint))?;
        }
        self.records.push(Record {
            fields: Rc::new(fields),
            params,
            body: Body::Standard(block, base),
            owned: base..self.initial.len() as Reg,
            result: None,
            entry: None,
        });
        Ok(v)
    }
}
