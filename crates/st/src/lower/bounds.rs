//! Resolve storage dimensions once, in the same numeric domain as ST.
//! A bound may depend on earlier constants, never the current scan image.
use super::*;

impl<'a> Compiler<'a> {
    pub(super) fn bound_value(&mut self, expr: &'a Expr<'a>, scope: &Scope<'a>) -> Result<i64> {
        self.fold(expr, None, scope, |c, v| {
            let ty = v.ty.scalar(expr.span)?;
            if !ty.is_integer() || matches!(v.ty, Ty::Enum(_)) {
                return Err(mismatch(
                    expr.span,
                    "Expected an integer constant for this bound",
                ));
            }
            let n = ty.integer(c.bits(v));
            i64::try_from(n).map_err(|_| mismatch(expr.span, "Bound is outside the LINT range"))
        })
    }

    pub(super) fn extent(
        &mut self,
        range: &'a Extent<'a>,
        scope: &Scope<'a>,
    ) -> Result<(i64, i64)> {
        let lo = self.bound_value(&range.0, scope)?;
        let hi = self.bound_value(&range.1, scope)?;
        if lo > hi {
            return Err(Diagnostic::new(range.0.span, "P4051", "Inverted range"));
        }
        Ok((lo, hi))
    }

    pub(super) fn coordinates(
        &mut self,
        ranges: &'a [Extent<'a>],
        scope: &Scope<'a>,
    ) -> Result<Coordinates> {
        ranges.iter().map(|r| self.extent(r, scope)).collect()
    }

    /// Named types must have the same declaration. For inline storage
    /// compare folded dimensions, including every nested element type.
    pub(super) fn same_external_type(
        &mut self,
        global: &'a Spec<'a>,
        local: &'a Spec<'a>,
        scope: &Scope<'a>,
    ) -> Result<bool> {
        if global.name.key() != local.name.key() {
            return Ok(false);
        }
        let root = Scope::new();
        Ok(match (&global.shape, &local.shape) {
            (Shape::Named, Shape::Named) | (Shape::Scalar(_), Shape::Scalar(_)) => true,
            (Shape::Text(_, x), Shape::Text(_, y)) => {
                self.bound_value(x, &root)? == self.bound_value(y, scope)?
            }
            (Shape::Range(x), Shape::Range(y)) => {
                self.extent(x, &root)? == self.extent(y, scope)?
            }
            (Shape::Array(a, x), Shape::Array(b, y)) => {
                self.coordinates(a, &root)? == self.coordinates(b, scope)?
                    && self.same_external_type(x, y, scope)?
            }
            // Inline structures and enumerations define distinct types.
            _ => false,
        })
    }
}
