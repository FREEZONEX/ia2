//! One input cell per output. Only operations that cannot fault are
//! eligible. A coefficient may be a writable scalar, but it must stay
//! fixed for the entire loop, even through a VAR_IN_OUT alias.
use crate::{
    program::{Op, Reg},
    scalar::{Binary, Scalar},
    Trap,
};
use std::ops::Range;

#[derive(Debug, Copy, Clone)]
pub(super) enum Transform {
    Copy,
    Scale { ty: Scalar, gain: Reg, bias: Reg },
}

impl Transform {
    pub(super) fn recognize(
        ops: &[Op],
        input: Reg,
        output: Reg,
        scratch: usize,
        invariant: impl Fn(Reg) -> bool,
    ) -> Option<Self> {
        if ops.is_empty() && input == output {
            return Some(Self::Copy);
        }
        let &[Op::Binary(product, mul, x, gain), Op::Binary(result, add, y, bias)] = ops else {
            return None;
        };
        let (Binary::Mul, ty) = mul.parts() else {
            return None;
        };
        if !ty.is_number()
            || add.parts() != (Binary::Add, ty)
            || x != input
            || y != product
            || result != output
            || (product as usize) < scratch
            || (result as usize) < scratch
            || !invariant(gain)
            || !invariant(bias)
        {
            return None;
        }
        Some(Self::Scale { ty, gain, bias })
    }

    pub(super) fn apply(
        self,
        cells: &mut [u64],
        src: Range<usize>,
        dst: Range<usize>,
        stride: usize,
    ) -> Result<(), Trap> {
        let Self::Scale { ty, gain, bias } = self else {
            if stride != 1 {
                return map(cells, src, dst, stride, Ok);
            }
            cells.copy_within(src, dst.start);
            return Ok(());
        };
        let (gain, bias) = (cells[gain as usize], cells[bias as usize]);
        // The product is private and NaN plus any bias is still NaN.
        // Encode once at the store. Keep both roundings (no mul_add).
        if ty == Scalar::Real {
            let read = |bits| f32::from_bits(bits as u32);
            let (gain, bias) = (read(gain), read(bias));
            return map(cells, src, dst, stride, |x| {
                Ok(crate::scalar::real_bits(read(x) * gain + bias))
            });
        }
        if ty == Scalar::Lreal {
            let (gain, bias) = (f64::from_bits(gain), f64::from_bits(bias));
            return map(cells, src, dst, stride, |x| {
                Ok(ty.float_bits(f64::from_bits(x) * gain + bias))
            });
        }
        // Integer products wrap at the element width before addition.
        macro_rules! rows {
            ($($kind:ident),*) => {
                match ty {
                    $(Scalar::$kind => map(cells, src, dst, stride, |x| {
                        let product = Binary::Mul.eval(Scalar::$kind, x, gain)?;
                        Binary::Add.eval(Scalar::$kind, product, bias)
                    }),)*
                    _ => Err(Trap::InvalidOperation),
                }
            };
        }
        rows!(Sint, Usint, Int, Uint, Dint, Udint, Lint, Ulint)
    }
}

fn map(
    cells: &mut [u64],
    src: Range<usize>,
    dst: Range<usize>,
    stride: usize,
    f: impl Fn(u64) -> Result<u64, Trap>,
) -> Result<(), Trap> {
    if stride != 1 {
        // The planner proves identical or disjoint regions. Untouched
        // elements keep their value even for a whole-row copy.
        for i in (0..src.len()).step_by(stride) {
            cells[dst.start + i] = f(cells[src.start + i])?;
        }
    } else if src == dst {
        for v in &mut cells[dst] {
            *v = f(*v)?;
        }
    } else {
        let [from, to] = cells
            .get_disjoint_mut([src, dst])
            .map_err(|_| Trap::ArrayBounds)?;
        for (out, &x) in to.iter_mut().zip(from.iter()) {
            *out = f(x)?;
        }
    }
    Ok(())
}
