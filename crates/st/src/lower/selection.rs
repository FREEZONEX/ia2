//! Lower SEL and MUX as control flow. The selector and exactly one
//! input execute. Both the simulator and the edge use this program.
use super::*;

struct Arm {
    entry: Pc,
    value: Value,
    store: usize,
}

impl<'a> Compiler<'a> {
    pub(super) fn selection(
        &mut self,
        gate: &'a Expr<'a>,
        boolean: bool,
        choices: &[&'a Expr<'a>],
        hint: Option<Ty>,
        scope: &Scope<'a>,
    ) -> Result<Value> {
        let selector = if boolean {
            self.condition(gate, scope)?
        } else {
            let v = self.expr(gate, None, scope)?;
            let ty = v.ty.scalar(gate.span)?;
            if matches!(v.ty, Ty::Enum(_)) || !(ty.is_integer() || ty.is_bits()) {
                return Err(mismatch(
                    gate.span,
                    "MUX needs an integer or bit-string index",
                ));
            }
            if v.constant && self.bits(v) >= choices.len() as u64 {
                return Err(Diagnostic::new(
                    gate.span,
                    "P4102",
                    "MUX index outside input list",
                ));
            }
            v
        };
        let lines = self.line_map.len();
        let dispatch = self.emit_at(gate.span, Op::Jump(0))?;
        let mut arms = Vec::with_capacity(choices.len());
        let mut common = None;
        for (index, choice) in choices.iter().enumerate() {
            let entry = self.pc();
            let v = self.expr(choice, common.or(hint), scope)?;
            let ty = *common.get_or_insert(v.ty);
            if !boolean && !self.same_domain(v.ty, ty) {
                return Err(mismatch(choice.span, "MUX inputs must have the same type"));
            }
            let value = self.coerce(v, ty, choice.span)?;
            // The widest text capacity is only known after the last input.
            let store = self.emit(Op::Copy(0, 0))?;
            arms.push(Arm {
                entry,
                value,
                store,
            });
            if index + 1 < choices.len() {
                self.emit(Op::Jump(0))?;
            }
        }

        let ty = arms[0].value.ty;
        let scalar = ty.repr();
        let text = scalar.is_some_and(Scalar::is_text);
        if scalar.is_some()
            && (selector.constant || (boolean && !text))
            && arms.iter().all(|a| a.entry as usize == a.store)
        {
            // Every alternative is already available in a register.
            self.code.truncate(dispatch);
            self.line_map.truncate(lines);
            if selector.constant {
                return Ok(arms[self.bits(selector) as usize].value);
            }
            let out = self.temp(ty)?;
            self.emit(Op::Select(
                out.slot,
                selector.slot,
                arms[0].value.slot,
                arms[1].value.slot,
            ))?;
            return Ok(out);
        }
        self.code[dispatch] = if boolean {
            Op::Branch {
                cond: selector.slot,
                when: true,
                target: arms[1].entry,
            }
        } else {
            let id = self.cases.len() as u32;
            let targets = arms.iter().map(|a| a.entry).collect();
            let ty = selector.ty.scalar(gate.span)?;
            self.cases
                .push(crate::case::CaseTable::Indexed(ty, targets));
            Op::Case(selector.slot, id)
        };
        let out = match scalar {
            Some(s) if text => {
                let max = arms
                    .iter()
                    .map(|a| self.text[self.bits(a.value) as usize].max)
                    .max()
                    .unwrap_or(0);
                self.text_cell(s, max, vec![], false)?
            }
            Some(_) => self.temp(ty)?,
            None => self.block_temp(ty)?,
        };
        for arm in arms {
            let source = arm.value.slot;
            self.code[arm.store] = match scalar {
                None => {
                    self.block_op(ty, Address::Direct(out.slot), Some(Address::Direct(source)))?
                }
                Some(_) if text => Op::TextCopy(out.slot, source),
                Some(_) => Op::Copy(out.slot, source),
            };
            if arm.store + 1 < self.code.len() {
                self.patch(arm.store + 1);
            }
        }
        Ok(out)
    }
}
