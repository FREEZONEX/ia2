use super::*;
use Scalar::*;

impl<'a> Compiler<'a> {
    pub(super) fn function(
        &mut self,
        name: Name<'a>,
        args: &'a [Argument<'a>],
        hint: Option<Ty>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        let at = name.span;
        if let Some(pou) = self
            .catalog
            .resolve(name)?
            .and_then(|d| d.routine(PouKind::Function))
        {
            return self.user_function(pou, name, args, scope);
        }
        let key = name.text.to_ascii_uppercase();
        let arity = || argument(at, format!("Invalid arguments to '{}'", name.text));
        let ordered = order_arguments(name, &key, args)?;
        if matches!(key.as_str(), "LOWER_BOUND" | "UPPER_BOUND") {
            let [array, dim] = ordered.as_slice() else {
                return Err(arity());
            };
            return self.array_bound(key == "UPPER_BOUND", array, dim, scope);
        }
        if matches!(key.as_str(), "SEL" | "MUX") {
            let [gate, choices @ ..] = ordered.as_slice() else {
                return Err(arity());
            };
            let boolean = key == "SEL";
            if choices.len() < 2 || (boolean && choices.len() != 2) {
                return Err(arity());
            }
            return self.selection(gate, boolean, choices, hint, scope);
        }
        let mut values = Vec::with_capacity(ordered.len());
        let convert = conversion(&key);
        let mut expected = match key.as_str() {
            "LEN" | "FIND" | "TRUNC" => None,
            _ if convert.is_some() => convert.and_then(|(src, _)| src.map(Ty::Scalar)),
            _ => hint,
        };
        let last_call = ordered.iter().rposition(|arg| arg.may_call);
        for (i, arg) in ordered.into_iter().enumerate() {
            let v = self.expr(arg, expected, scope)?;
            let v = if last_call.is_some_and(|j| j > i) {
                self.stable(v)?
            } else {
                v
            };
            v.ty.scalar(at)?;
            expected = match key.as_str() {
                "SHL" | "SHR" | "ROL" | "ROR" | "EXPT" => None,
                _ => Some(v.ty),
            };
            values.push(v);
        }
        self.apply_builtin(name, &key, convert, &values)
    }

    fn apply_builtin(
        &mut self,
        name: Name<'a>,
        key: &str,
        convert: Option<(Option<Scalar>, Scalar)>,
        values: &[Value],
    ) -> Result<Value> {
        let at = name.span;
        let arity = || argument(at, format!("Invalid arguments to '{}'", name.text));
        if let Some((src, to)) = convert {
            let [v] = values else {
                return Err(arity());
            };
            if src.is_some_and(|t| v.ty.repr() != Some(t)) {
                return Err(mismatch(at, "Conversion source type does not match"));
            }
            return self.convert(*v, to, at);
        }
        if let Some((x, y, op, result)) = time_function(key) {
            let [a, b] = values else {
                return Err(arity());
            };
            if a.ty != Ty::Scalar(x) || b.ty != Ty::Scalar(y) {
                return Err(mismatch(
                    at,
                    format!("{key} requires {} and {}", x.name(), y.name()),
                ));
            }
            return self.binary_result(op, result, result, *a, *b, at);
        }
        if let Some(op) = expressions::operator(key) {
            if values.len() < 2
                || (values.len() > 2
                    && !matches!(
                        op,
                        Binary::Add
                            | Binary::Mul
                            | Binary::Min
                            | Binary::Max
                            | Binary::And
                            | Binary::Or
                            | Binary::Xor
                    ))
            {
                return Err(arity());
            }
            // EXPT always returns a real. The infix ** also supports the
            // full-width wrapping integer operation in existing projects.
            if op == Binary::Pow
                && values
                    .iter()
                    .all(|v| matches!(v.ty,Ty::Scalar(t)|Ty::Range(t,_) if t.is_integer()))
            {
                let a = self.convert(values[0], Lreal, at)?;
                let b = self.convert(values[1], Lreal, at)?;
                return self.binary_result(op, Lreal, Lreal, a, b, at);
            }
            return values[1..]
                .iter()
                .try_fold(values[0], |a, &b| self.binary(op, a, b, at));
        }
        match (key, values) {
            ("LIMIT", [lo, x, hi]) => {
                let v = self.binary(Binary::Max, *lo, *x, at)?;
                self.binary(Binary::Min, v, *hi, at)
            }
            ("LEN", [s]) if s.ty.scalar(at)?.is_text() => {
                if s.constant {
                    return self
                        .literal(Dint, self.text[self.bits(*s) as usize].initial.len() as u64);
                }
                let out = self.temp(Ty::Scalar(Dint))?;
                self.emit(Op::TextLen(out.slot, s.slot))?;
                Ok(out)
            }
            ("FIND", [s, p]) if s.ty == p.ty && s.ty.scalar(at)?.is_text() => {
                if s.constant && p.constant {
                    let text = &self.text[self.bits(*s) as usize].initial;
                    let needle = &self.text[self.bits(*p) as usize].initial;
                    self.catalog
                        .work
                        .charge(at, (text.len() + needle.len()) / 16)?;
                    let index = crate::text::find(text, needle);
                    return self.literal(Dint, index as u64);
                }
                let out = self.temp(Ty::Scalar(Dint))?;
                self.emit(Op::TextFind(out.slot, s.slot, p.slot))?;
                Ok(out)
            }
            ("LEFT" | "RIGHT" | "CONCAT" | "MID" | "INSERT" | "DELETE" | "REPLACE", _) => {
                self.text_function(key, values, at)
            }
            (_, [v]) => {
                let ty = v.ty.scalar(at)?;
                let op = match key {
                    "ABS" if ty.is_number() => Unary::Abs,
                    "NOT" if ty == Bool || ty.is_bits() => Unary::Not,
                    "SQRT" => Unary::Sqrt,
                    "LN" => Unary::Ln,
                    "LOG" => Unary::Log,
                    "EXP" => Unary::Exp,
                    "SIN" => Unary::Sin,
                    "COS" => Unary::Cos,
                    "TAN" => Unary::Tan,
                    "ASIN" => Unary::Asin,
                    "ACOS" => Unary::Acos,
                    "ATAN" => Unary::Atan,
                    "TRUNC" | "TRUNC_INT" | "TRUNC_DINT" => Unary::Trunc,
                    "FLOOR" => Unary::Floor,
                    "CEIL" => Unary::Ceil,
                    "ROUND" => Unary::Round,
                    _ => return Err(unknown_call(name)),
                };
                if !matches!(op, Unary::Abs | Unary::Not) && !ty.is_float() {
                    return Err(arity());
                }
                let out = self.unary(op, *v, at)?;
                if op == Unary::Trunc {
                    self.convert(out, if key == "TRUNC_INT" { Int } else { Dint }, at)
                } else {
                    Ok(out)
                }
            }
            _ => Err(unknown_call(name)),
        }
    }

    fn text_function(&mut self, name: &str, vals: &[Value], at: Span) -> Result<Value> {
        use TextFn::*;
        let (kind, n, text_args) = match name {
            "LEFT" => (Left, 2, 1),
            "RIGHT" => (Right, 2, 1),
            "MID" => (Mid, 3, 1),
            "INSERT" => (Insert, 3, 2),
            "DELETE" => (Delete, 3, 1),
            "REPLACE" => (Replace, 4, 2),
            _ => (Concat, 2, 2),
        };
        if vals.len() != n {
            return Err(argument(at, format!("{name} needs {n} arguments")));
        }
        let mut args = [0; 4];
        let ty = vals[0].ty.scalar(at)?;
        let mut max = 0;
        for (i, mut value) in vals.iter().copied().enumerate() {
            let ty_i = value.ty.scalar(at)?;
            if i < text_args {
                if !ty_i.is_text() || ty != ty_i {
                    return Err(mismatch(at, "Expected matching string types"));
                }
                max += self.text[self.bits(value) as usize].max;
            } else if !ty_i.is_integer() {
                return Err(mismatch(at, "Expected an integer string index"));
            } else if ty_i == Ulint {
                // A ULINT with bit 63 set is a large positive quantity.
                // Clip above every possible string length while retaining
                // a distinct out-of-range position.
                let limit = self.literal(Ulint, u16::MAX as u64 + 1)?;
                value = self.binary(Binary::Min, value, limit, at)?;
            }
            args[i] = value.slot;
        }
        let max = max.min(u16::MAX as usize);
        if vals.iter().all(|v| v.constant) {
            let raw = args.map(|reg| self.initial[reg as usize]);
            let first = &self.text[raw[0] as usize].initial;
            let second = if kind.second() {
                self.text[raw[1] as usize].initial.as_slice()
            } else {
                &[]
            };
            let parts = kind.parts(first, second, raw).map_err(|_| {
                Diagnostic::new(at, "P4102", "String position or length is out of range")
            })?;
            let size = parts.len(max);
            self.catalog.work.charge(at, size / 16)?;
            let mut text = Vec::with_capacity(size);
            parts.write(&mut text, max);
            return self.text_cell(ty, size, text, true);
        }
        let out = self.text_cell(ty, max, vec![], false)?;
        self.emit_at(at, Op::TextFn(out.slot, kind, args))?;
        Ok(out)
    }
}

/// Resolve argument names before evaluating any expressions. For ordinary
/// positional calls there is no need for a second table of optional slots.
fn order_arguments<'a>(
    name: Name<'a>,
    key: &str,
    args: &'a [Argument<'a>],
) -> Result<Vec<&'a Expr<'a>>> {
    if args.iter().all(|arg| !arg.output && arg.name.is_none()) {
        return Ok(args.iter().map(|arg| &arg.value).collect());
    }
    let arity = || argument(name.span, format!("Invalid arguments to '{}'", name.text));
    let params: &[&str] = match key {
        "LIMIT" => &["MN", "IN", "MX"],
        "SEL" => &["G", "IN0", "IN1"],
        "LOWER_BOUND" | "UPPER_BOUND" => &["ARR", "DIM"],
        "SHL" | "SHR" | "ROL" | "ROR" => &["IN", "N"],
        "LEN" => &["IN"],
        "FIND" | "CONCAT" => &["IN1", "IN2"],
        "LEFT" | "RIGHT" => &["IN", "L"],
        "MID" | "DELETE" => &["IN", "L", "P"],
        "INSERT" => &["IN1", "IN2", "P"],
        "REPLACE" => &["IN1", "IN2", "L", "P"],
        _ if args.len() == 1 => &["IN"],
        _ => &[],
    };
    let mut ordered = vec![None; args.len()];
    for (i, arg) in args.iter().enumerate() {
        if arg.output {
            return Err(arity());
        }
        let n = if let Some(n) = arg.name {
            // Both the IEC pin spellings and named Standard-library
            // arguments resolve to the same slot and duplicate check.
            let pin = match key {
                "LEN" | "LEFT" | "RIGHT" | "MID" | "DELETE" | "INSERT" | "REPLACE" | "CONCAT"
                | "FIND" => match n.text.to_ascii_uppercase().as_str() {
                    "STR" => "IN",
                    "STR1" => "IN1",
                    "STR2" => "IN2",
                    "LEN" | "SIZE" => "L",
                    "POS" => "P",
                    _ => n.text,
                },
                _ => n.text,
            };
            let number = || {
                n.text
                    .to_ascii_uppercase()
                    .strip_prefix("IN")?
                    .parse::<usize>()
                    .ok()
            };
            match key {
                "MUX" if n.text.eq_ignore_ascii_case("K") => 0,
                "MUX" => number().and_then(|n| n.checked_add(1)).ok_or_else(arity)?,
                _ if params.is_empty() => {
                    number().and_then(|n| n.checked_sub(1)).ok_or_else(arity)?
                }
                _ => params
                    .iter()
                    .position(|p| p.eq_ignore_ascii_case(pin))
                    .ok_or_else(arity)?,
            }
        } else {
            i
        };
        if ordered
            .get_mut(n)
            .ok_or_else(arity)?
            .replace(&arg.value)
            .is_some()
        {
            return Err(arity());
        }
    }
    ordered
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(arity)
}

fn time_function(name: &str) -> Option<(Scalar, Scalar, Binary, Scalar)> {
    use Binary::{Add, Sub};
    Some(match name {
        "ADD_TIME" => (Time, Time, Add, Time),
        "SUB_TIME" => (Time, Time, Sub, Time),
        "ADD_TOD_TIME" => (Tod, Time, Add, Tod),
        "SUB_TOD_TIME" => (Tod, Time, Sub, Tod),
        "ADD_DT_TIME" => (Dt, Time, Add, Dt),
        "SUB_DT_TIME" => (Dt, Time, Sub, Dt),
        "SUB_DATE_DATE" => (Date, Date, Sub, Time),
        "SUB_TOD_TOD" => (Tod, Tod, Sub, Time),
        "SUB_DT_DT" => (Dt, Dt, Sub, Time),
        "CONCAT_DATE_TOD" => (Date, Tod, Add, Dt),
        _ => return None,
    })
}

fn conversion(key: &str) -> Option<(Option<Scalar>, Scalar)> {
    if let Some(dst) = key.strip_prefix("TO_") {
        return Some((None, Scalar::from_name(dst)?));
    }
    let (src, dst) = key.split_once("_TO_")?;
    Some((Some(Scalar::from_name(src)?), Scalar::from_name(dst)?))
}
fn unknown_call(name: Name<'_>) -> Diagnostic {
    Diagnostic::new(
        name.span,
        "P4012",
        format!("Unknown function or invalid arguments for '{}'", name.text),
    )
}
